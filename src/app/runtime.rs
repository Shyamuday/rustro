use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, Utc};
use chrono_tz::Asia::Kolkata;
use tracing::{error, warn};

use crate::time::is_trading_day;
use crate::{Result, TradingError};

use super::session::{latest_closed_hour, market_open};
use super::TradingApp;

impl TradingApp {
    /// Runs the configured trading loop until Ctrl+C or an unrecoverable error.
    pub async fn run(mut self) -> Result<()> {
        let _streams = self.broker.start_streams(!self.config.enable_paper_trading);
        let requested = Arc::clone(&self.shutdown_requested);
        let mut shutdown = tokio::spawn(async move {
            tokio::signal::ctrl_c().await?;
            requested.store(true, Ordering::Relaxed);
            Ok::<_, std::io::Error>(())
        });
        loop {
            let now = Utc::now();
            let ist = now.with_timezone(&Kolkata);
            let today = ist.date_naive();
            let time = ist.time();
            let is_open = is_trading_day(today)
                && !self.times.holidays.contains(&today)
                && time >= market_open()
                && time < self.times.close;
            let delay = if is_open {
                if let Err(err) = self.cycle(now).await {
                    error!("Trading cycle failed: {err}");
                }
                Duration::from_secs(5)
            } else {
                if !self.state.pending.is_empty() {
                    self.reconcile().await?;
                }
                if !self.state.positions.is_empty() {
                    warn!(
                        open = self.state.positions.len(),
                        "Positions remain open outside the regular market session"
                    );
                }
                Duration::from_secs(30)
            };
            tokio::select! {
                result = &mut shutdown => {
                    result.map_err(|error| TradingError::InternalError(error.to_string()))??;
                    return self.finish_shutdown().await;
                }
                _ = tokio::time::sleep(delay) => {}
                _ = self.broker.wait_for_order_update(), if !self.config.enable_paper_trading && (!self.state.pending.is_empty() || !self.state.positions.is_empty()) => {}
            }
        }
    }

    async fn finish_shutdown(&mut self) -> Result<()> {
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(self.config.recovery_timeout_sec);
        loop {
            self.reconcile().await?;
            if self.state.positions.is_empty() && self.state.pending.is_empty() {
                return Ok(());
            }
            let now = Utc::now().with_timezone(&Kolkata);
            let today = now.date_naive();
            if !is_trading_day(today)
                || self.times.holidays.contains(&today)
                || now.time() < market_open()
                || now.time() >= self.times.close
                || tokio::time::Instant::now() >= deadline
            {
                return Err(TradingError::RecoveryFailed(
                    "Shutdown left open or pending exposure in the journal".into(),
                ));
            }
            self.update_positions(Some("SHUTDOWN")).await?;
            if self.state.positions.is_empty() && self.state.pending.is_empty() {
                return Ok(());
            }
            tokio::time::sleep_until(
                (tokio::time::Instant::now() + Duration::from_secs(1)).min(deadline),
            )
            .await;
        }
    }

    async fn cycle(&mut self, now: DateTime<Utc>) -> Result<()> {
        let ist = now.with_timezone(&Kolkata);
        let day = ist.date_naive();
        self.reconcile().await?;

        if Utc::now().with_timezone(&Kolkata).time() >= self.times.exit {
            self.update_positions(Some("EOD_MANDATORY_EXIT")).await?;
            return Ok(());
        }
        let (daily_pnl, _) = self.state.daily_results(day);
        let loss_limit = -self.config.capital * self.config.daily_loss_limit_pct / 100.0;
        let vix = self
            .broker
            .get_fresh_ltp("NSE", "INDIA VIX", self.config.data_gap_threshold_sec)
            .await;
        if let Ok(value) = vix {
            if value >= self.config.vix_spike_threshold {
                self.vix_breaker = true;
            } else if value < self.config.vix_resume_threshold {
                self.vix_breaker = false;
            }
        }
        let exit_reason = if Utc::now().with_timezone(&Kolkata).time() >= self.times.exit {
            Some("EOD_MANDATORY_EXIT")
        } else if daily_pnl <= loss_limit || self.state.risk_halt_day == Some(day) {
            Some("DAILY_LOSS_LIMIT")
        } else if self.vix_breaker {
            Some("VIX_SPIKE")
        } else {
            None
        };

        if exit_reason == Some("DAILY_LOSS_LIMIT") {
            self.halt_for_day(day)?;
        }
        let positions_healthy = self.update_positions(exit_reason).await?;
        if exit_reason.is_some() || !positions_healthy {
            return Ok(());
        }
        let vix = vix?;
        let (realized, consecutive_losses) = self.state.daily_results(day);
        let marked: f64 = self
            .state
            .positions
            .values()
            .map(|open| open.position.pnl)
            .sum();
        if realized + marked <= loss_limit {
            self.halt_for_day(day)?;
            self.update_positions(Some("DAILY_LOSS_LIMIT")).await?;
            return Ok(());
        }
        if self.shutdown_requested.load(Ordering::Relaxed)
            || vix >= self.config.vix_threshold
            || (self.config.consecutive_loss_limit > 0
                && consecutive_losses >= self.config.consecutive_loss_limit)
            || self.state.positions.len() >= self.config.max_positions
            || !self.state.pending.is_empty()
        {
            return Ok(());
        }
        let now = Utc::now();
        let time = now.with_timezone(&Kolkata).time();
        if time < self.times.entry_start || time >= self.times.entry_end {
            return Ok(());
        }
        if !self.config.enable_paper_trading && day.year() != self.config.market_calendar_year {
            return Err(TradingError::ConfigError(format!(
                "Refresh the NSE live-trading holiday calendar for {}",
                day.year()
            )));
        }
        let Some(expected) = latest_closed_hour(time, self.config.bar_ready_grace_sec) else {
            return Ok(());
        };

        if let Some((contract, candle, bias)) = self
            .scanner
            .scan_next(&self.broker, &self.config, day, expected, now)
            .await?
        {
            self.enter(contract, &candle, bias, vix, day).await?;
        }
        Ok(())
    }
}
