use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use chrono::NaiveDate;

#[derive(Clone, Copy, Debug)]
pub enum Index {
    Nifty50,
    Nifty100,
    Nifty500,
}

impl Index {
    pub const ALL: [Self; 3] = [Self::Nifty50, Self::Nifty100, Self::Nifty500];

    pub fn name(self) -> &'static str {
        match self {
            Self::Nifty50 => "nifty50",
            Self::Nifty100 => "nifty100",
            Self::Nifty500 => "nifty500",
        }
    }

    fn expected_size(self) -> usize {
        match self {
            Self::Nifty50 => 50,
            Self::Nifty100 => 100,
            Self::Nifty500 => 500,
        }
    }
}

pub type Constituents = BTreeMap<String, Option<String>>;

pub struct Universe {
    pub index: Index,
    history: BTreeMap<NaiveDate, Constituents>,
    fixed: Option<Constituents>,
}

impl Universe {
    pub fn load(index: Index, dir: &Path) -> Result<Self> {
        let timeline = dir.join(index.name());
        let mut history = BTreeMap::new();
        if timeline.is_dir() {
            for file in std::fs::read_dir(&timeline)? {
                let path = file?.path();
                if path.extension().is_none_or(|ext| ext != "csv") {
                    continue;
                }
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                let date = NaiveDate::parse_from_str(name, "%Y-%m-%d")
                    .with_context(|| format!("Expected YYYY-MM-DD.csv at {}", path.display()))?;
                history.insert(date, read_list(index, &path)?);
            }
            ensure!(
                !history.is_empty(),
                "No constituent snapshots in {}",
                timeline.display()
            );
        }
        let fixed = if history.is_empty() {
            Some(read_list(
                index,
                &dir.join(format!("{}.csv", index.name())),
            )?)
        } else {
            None
        };
        Ok(Self {
            index,
            history,
            fixed,
        })
    }

    pub fn symbols(&self, date: NaiveDate) -> Option<&Constituents> {
        self.fixed.as_ref().or_else(|| {
            self.history
                .range(..=date)
                .next_back()
                .map(|(_, list)| list)
        })
    }

    pub fn all_listings(&self) -> impl Iterator<Item = (&String, &Option<String>)> {
        self.fixed
            .iter()
            .chain(self.history.values())
            .flat_map(|list| list.iter())
    }

    pub fn membership(&self) -> &'static str {
        if self.fixed.is_some() {
            "fixed_snapshot"
        } else {
            "dated_snapshots"
        }
    }

    pub fn effective_date(&self, date: NaiveDate) -> Option<NaiveDate> {
        self.history
            .range(..=date)
            .next_back()
            .map(|(effective, _)| *effective)
    }
}

fn read_list(index: Index, path: &Path) -> Result<Constituents> {
    let bytes = std::fs::read(path).with_context(|| format!("Reading {}", path.display()))?;
    parse_list(index, &bytes).with_context(|| format!("Validating {}", path.display()))
}

fn parse_list(index: Index, bytes: &[u8]) -> Result<Constituents> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let header = reader.headers()?.clone();
    let col = header
        .iter()
        .position(|name| {
            name.trim_start_matches('\u{feff}')
                .eq_ignore_ascii_case("symbol")
        })
        .context("Constituent CSV must have a Symbol column")?;
    let series_column = header
        .iter()
        .position(|name| name.eq_ignore_ascii_case("series"));
    let mut symbols = BTreeMap::new();
    for row in reader.records() {
        let row = row?;
        let symbol = row.get(col).unwrap_or_default().to_ascii_uppercase();
        let series = series_column
            .and_then(|column| row.get(column))
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_uppercase);
        ensure!(!symbol.is_empty(), "Empty symbol in constituent list");
        ensure!(
            symbols.insert(symbol.clone(), series).is_none(),
            "Duplicate constituent {symbol}"
        );
    }
    ensure!(!symbols.is_empty(), "Empty list for {}", index.name());
    Ok(symbols)
}

pub async fn download_current(dir: &Path) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Rustro index-research/0.1")
        .build()?;
    let (nifty50, nifty100, nifty500) = tokio::try_join!(
        download_index(&client, Index::Nifty50),
        download_index(&client, Index::Nifty100),
        download_index(&client, Index::Nifty500),
    )?;
    std::fs::create_dir_all(dir)?;
    for (index, bytes) in Index::ALL.into_iter().zip([nifty50, nifty100, nifty500]) {
        std::fs::write(dir.join(format!("{}.csv", index.name())), bytes)?;
    }
    Ok(())
}

async fn download_index(client: &reqwest::Client, index: Index) -> Result<Vec<u8>> {
    let filename = format!("ind_{}list.csv", index.name());
    let mut errors = Vec::new();
    for base in [
        "https://archives.nseindia.com/content/indices",
        "https://www.niftyindices.com/IndexConstituent",
        "https://nsearchives.nseindia.com/content/indices",
    ] {
        let url = format!("{base}/{filename}");
        let result = async {
            let bytes = client
                .get(&url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?;
            let members = parse_list(index, &bytes)?;
            ensure!(
                members.len().abs_diff(index.expected_size()) <= 5,
                "Unexpected {} list size {}",
                index.name(),
                members.len()
            );
            println!(
                "{}: {} constituents from {}",
                index.name(),
                members.len(),
                base
            );
            Ok::<_, anyhow::Error>(bytes.to_vec())
        }
        .await;
        match result {
            Ok(bytes) => return Ok(bytes),
            Err(error) => errors.push(format!("{url}: {error}")),
        }
    }
    bail!(
        "Could not download {}: {}",
        index.name(),
        errors.join(" | ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dated_constituents_never_use_a_future_snapshot() {
        let root = std::env::temp_dir().join(format!("rustro-lists-{}", uuid::Uuid::new_v4()));
        let history = root.join("nifty500");
        std::fs::create_dir_all(&history).unwrap();
        let initial = history.join("2026-01-01.csv");
        let replacement = history.join("2026-04-01.csv");
        std::fs::write(&initial, "Symbol,Series\nEARLY,BE\n").unwrap();
        std::fs::write(&replacement, "Symbol,Series\nLATER,EQ\n").unwrap();
        let universe = Universe::load(Index::Nifty500, &root).unwrap();
        let day = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        assert!(universe.symbols(day(3, 31)).unwrap().contains_key("EARLY"));
        assert_eq!(
            universe.symbols(day(4, 1)).unwrap()["LATER"].as_deref(),
            Some("EQ")
        );
        assert!(universe
            .symbols(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap())
            .is_none());
        std::fs::remove_file(initial).unwrap();
        std::fs::remove_file(replacement).unwrap();
        std::fs::remove_dir(history).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
