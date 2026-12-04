use chrono::{DateTime, Utc};
/// Hybrid Bar Storage - Ring Buffer (memory) + JSONL (disk)
/// Keeps recent bars in memory while persisting updates to disk.
use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::RwLock;
use tracing::debug;

use crate::error::Result;
use crate::types::Bar;

/// Hybrid bar storage combining in-memory ring buffer and disk persistence
pub struct HybridBarStore {
    /// Hot path: in-memory ring buffer (last N bars)
    memory_buffer: VecDeque<Bar>,
    memory_capacity: usize,

    /// Cold path: disk storage (JSONL format)
    disk_file: PathBuf,

    /// Metadata
    timestamps: BTreeSet<DateTime<Utc>>,
    symbol: String,
    timeframe: String,
}

impl HybridBarStore {
    pub fn new(
        symbol: String,
        timeframe: String,
        disk_file: PathBuf,
        memory_capacity: usize,
    ) -> Self {
        HybridBarStore {
            memory_buffer: VecDeque::with_capacity(memory_capacity),
            memory_capacity,
            disk_file,
            timestamps: BTreeSet::new(),
            symbol,
            timeframe,
        }
    }

    /// Append a new bar or record a correction to an existing timestamp.
    pub async fn append(&mut self, bar: Bar) -> Result<()> {
        // Write to disk immediately for durability
        self.append_to_disk(&bar).await?;

        self.timestamps.insert(bar.timestamp);

        // Add or replace the in-memory bar at this timestamp.
        if self.memory_capacity > 0 {
            if let Some(existing) = self
                .memory_buffer
                .iter_mut()
                .find(|existing| existing.timestamp == bar.timestamp)
            {
                *existing = bar;
            } else {
                let index = self
                    .memory_buffer
                    .partition_point(|existing| existing.timestamp < bar.timestamp);
                self.memory_buffer.insert(index, bar);
                if self.memory_buffer.len() > self.memory_capacity {
                    self.memory_buffer.pop_front();
                }
            }
        }

        debug!(
            "Appended bar for {} {} - total: {}, in-memory: {}",
            self.symbol,
            self.timeframe,
            self.timestamps.len(),
            self.memory_buffer.len()
        );

        Ok(())
    }

    /// Get recent N bars, using memory first.
    pub async fn get_recent(&self, n: usize) -> Result<Vec<Bar>> {
        // Fast path: all in memory
        if n <= self.memory_buffer.len() {
            return Ok(self
                .memory_buffer
                .iter()
                .rev()
                .take(n)
                .rev()
                .cloned()
                .collect());
        }

        // Slow path: need to read from disk
        self.load_from_disk_and_memory(n).await
    }

    /// Get the last bar (most recent)
    pub fn get_last(&self) -> Option<&Bar> {
        self.memory_buffer.back()
    }

    /// Get all bars in memory
    pub fn get_all_in_memory(&self) -> Vec<Bar> {
        self.memory_buffer.iter().cloned().collect()
    }

    /// Total number of bars stored
    pub fn total_count(&self) -> usize {
        self.timestamps.len()
    }

    /// Number of bars in memory
    pub fn memory_count(&self) -> usize {
        self.memory_buffer.len()
    }

    /// Append bar to disk (JSONL format)
    async fn append_to_disk(&self, bar: &Bar) -> Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.disk_file)
            .await?;

        let json_line = serde_json::to_string(bar)?;
        file.write_all(format!("{}\n", json_line).as_bytes())
            .await?;
        file.sync_all().await?;

        Ok(())
    }

    /// Load bars from disk and combine with memory
    async fn load_from_disk_and_memory(&self, n: usize) -> Result<Vec<Bar>> {
        // If file doesn't exist, just return what's in memory
        if !self.disk_file.exists() {
            let result = self
                .memory_buffer
                .iter()
                .rev()
                .take(n)
                .rev()
                .cloned()
                .collect();
            return Ok(result);
        }

        let file = tokio::fs::File::open(&self.disk_file).await?;
        let reader = BufReader::new(file);
        let mut lines = reader.lines();

        // Read all lines from disk
        let mut disk_bars = Vec::new();
        while let Some(line) = lines.next_line().await? {
            if let Ok(bar) = serde_json::from_str::<Bar>(&line) {
                disk_bars.push(bar);
            }
        }

        let unique: std::collections::BTreeMap<_, _> = disk_bars
            .into_iter()
            .chain(self.memory_buffer.iter().cloned())
            .map(|bar| (bar.timestamp, bar))
            .collect();
        let result = unique.into_values().rev().take(n).rev().collect();

        Ok(result)
    }

    /// Load existing data from disk into memory (on startup)
    pub async fn load_from_disk(&mut self, load_last_n: usize) -> Result<()> {
        if !self.disk_file.exists() {
            debug!(
                "No existing disk file for {} {}",
                self.symbol, self.timeframe
            );
            return Ok(());
        }

        let file = tokio::fs::File::open(&self.disk_file).await?;
        let reader = BufReader::new(file);
        let mut lines = reader.lines();

        let mut all_bars = std::collections::BTreeMap::new();
        while let Some(line) = lines.next_line().await? {
            if let Ok(bar) = serde_json::from_str::<Bar>(&line) {
                all_bars.insert(bar.timestamp, bar);
            }
        }

        self.timestamps = all_bars.keys().copied().collect();

        // Load last N into memory
        self.memory_buffer.clear();
        let bars_to_load: Vec<Bar> = all_bars
            .into_values()
            .rev()
            .take(load_last_n.min(self.memory_capacity))
            .rev()
            .collect();

        for bar in bars_to_load {
            if self.memory_buffer.len() >= self.memory_capacity {
                self.memory_buffer.pop_front();
            }
            self.memory_buffer.push_back(bar);
        }

        debug!(
            "Loaded {} {} from disk: {} total bars, {} in memory",
            self.symbol,
            self.timeframe,
            self.timestamps.len(),
            self.memory_buffer.len()
        );

        Ok(())
    }

    /// Rotate disk file (e.g., daily archival)
    pub async fn rotate_disk_file(&mut self, new_file: PathBuf) -> Result<()> {
        // Archive old file
        if self.disk_file.exists() {
            let archive_name = format!(
                "{}.{}.archive",
                self.disk_file.display(),
                chrono::Utc::now().format("%Y%m%d_%H%M%S")
            );
            tokio::fs::rename(&self.disk_file, archive_name).await?;
        }

        // Set new file
        self.disk_file = new_file;
        self.timestamps = self.memory_buffer.iter().map(|bar| bar.timestamp).collect();

        // Rewrite memory buffer to new file
        for bar in &self.memory_buffer {
            self.append_to_disk(bar).await?;
        }

        debug!("Rotated disk file for {} {}", self.symbol, self.timeframe);
        Ok(())
    }
}

/// Thread-safe wrapper for HybridBarStore
pub struct ConcurrentBarStore {
    store: Arc<RwLock<HybridBarStore>>,
}

impl ConcurrentBarStore {
    pub fn new(
        symbol: String,
        timeframe: String,
        disk_file: PathBuf,
        memory_capacity: usize,
    ) -> Self {
        ConcurrentBarStore {
            store: Arc::new(RwLock::new(HybridBarStore::new(
                symbol,
                timeframe,
                disk_file,
                memory_capacity,
            ))),
        }
    }

    pub async fn append(&self, bar: Bar) -> Result<()> {
        let mut store = self.store.write().await;
        store.append(bar).await
    }

    pub async fn get_recent(&self, n: usize) -> Result<Vec<Bar>> {
        let store = self.store.read().await;
        store.get_recent(n).await
    }

    pub async fn get_last(&self) -> Option<Bar> {
        let store = self.store.read().await;
        store.get_last().cloned()
    }

    pub async fn get_all_in_memory(&self) -> Vec<Bar> {
        let store = self.store.read().await;
        store.get_all_in_memory()
    }

    pub async fn load_from_disk(&self, load_last_n: usize) -> Result<()> {
        let mut store = self.store.write().await;
        store.load_from_disk(load_last_n).await
    }

    pub async fn total_count(&self) -> usize {
        let store = self.store.read().await;
        store.total_count()
    }

    pub async fn memory_count(&self) -> usize {
        let store = self.store.read().await;
        store.memory_count()
    }

    pub async fn rotate_disk_file(&self, new_file: PathBuf) -> Result<()> {
        let mut store = self.store.write().await;
        store.rotate_disk_file(new_file).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[tokio::test]
    async fn test_hybrid_bar_store() {
        let temp_file =
            std::env::temp_dir().join(format!("rustro-bars-{}.jsonl", uuid::Uuid::new_v4()));
        let mut store = HybridBarStore::new(
            "NIFTY".to_string(),
            "1h".to_string(),
            temp_file.clone(),
            100,
        );

        let start = Utc::now();
        for i in 0..150 {
            let timestamp = start + chrono::Duration::minutes(i);
            let bar = Bar {
                timestamp,
                timestamp_ms: timestamp.timestamp_millis(),
                open: 19000.0 + i as f64,
                high: 19100.0 + i as f64,
                low: 18900.0 + i as f64,
                close: 19050.0 + i as f64,
                volume: 1000000,
                bar_complete: true,
            };
            store.append(bar).await.unwrap();
        }

        // Check memory count (should be capped at 100)
        assert_eq!(store.memory_count(), 100);
        assert_eq!(store.total_count(), 150);

        // Get recent bars
        let recent = store.get_recent(50).await.unwrap();
        assert_eq!(recent.len(), 50);

        // Get last bar
        let last = store.get_last().unwrap();
        assert_eq!(last.close, 19050.0 + 149.0);

        let mut replacement = last.clone();
        replacement.close += 1.0;
        store.append(replacement.clone()).await.unwrap();
        assert_eq!(store.total_count(), 150);
        let disk_bars = store.get_recent(150).await.unwrap();
        assert_eq!(disk_bars.len(), 150);
        assert_eq!(disk_bars.last().unwrap().close, replacement.close);
        std::fs::remove_file(temp_file).unwrap();
    }
}
