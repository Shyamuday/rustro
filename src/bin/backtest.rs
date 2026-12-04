use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{NaiveDate, NaiveTime};
use rustro::backtest::{
    data::{self, Prices},
    engine::{self, Settings},
    strategy::{Policy, Strategy, TopMovers},
    universe::{self, Index, Universe},
};
use rustro::{broker::KotakClient, config::load_config};

const USAGE: &str = "\
backtest lists <lists-dir>
backtest download <lists-dir> <from YYYY-MM-DD> <to YYYY-MM-DD> <prices.csv>
backtest scenarios
backtest run <lists-dir> <prices.csv> <report-dir> [cost-bps-per-side=10] [minimum-coverage-pct=100]
             [--index nifty50|nifty100|nifty500] [--time HH:MM] [--strategy ID]";

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next();
    if matches!(command.as_deref(), None | Some("-h" | "--help")) {
        println!("{USAGE}");
        return Ok(());
    }
    let args: Vec<_> = args.collect();
    match (command.as_deref(), args.as_slice()) {
        (Some("lists"), [dir]) => {
            universe::download_current(Path::new(dir)).await?;
            println!("Saved validated Nifty 50, Nifty 100, and Nifty 500 lists in {dir}");
        }
        (Some("download"), [dir, from, to, output]) => {
            let lists = load_universes(dir)?;
            let mut symbols = BTreeMap::<String, BTreeSet<String>>::new();
            for (symbol, series) in lists.iter().flat_map(Universe::all_listings) {
                let known_series = symbols.entry(symbol.clone()).or_default();
                if let Some(series) = series {
                    known_series.insert(series.clone());
                }
            }
            let config = std::env::var_os("CONFIG_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| "config.toml".into());
            let broker = KotakClient::from_env(&load_config(config)?)?;
            let date = |value: &str| -> Result<NaiveDate> {
                NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .with_context(|| format!("Invalid date {value:?}"))
            };
            data::download(
                &broker,
                &symbols,
                date(from)?,
                date(to)?,
                &engine::required_times(),
                Path::new(output),
            )
            .await?;
        }
        (Some("scenarios"), []) => {
            println!("index,signal_ist,strategy");
            for index in Index::ALL {
                for time in engine::signal_times() {
                    for policy in Policy::all() {
                        println!(
                            "{},{},{}",
                            index.name(),
                            time.format("%H:%M"),
                            policy.name()
                        );
                    }
                }
            }
        }
        (Some("run"), [dir, input, output, options @ ..]) => {
            let options = RunOptions::parse(options)?;
            let lists: Vec<_> = Index::ALL
                .into_iter()
                .filter(|index| {
                    options
                        .index
                        .as_deref()
                        .is_none_or(|name| index.name() == name)
                })
                .map(|index| Universe::load(index, Path::new(dir)))
                .collect::<Result<_>>()?;
            anyhow::ensure!(!lists.is_empty(), "Unknown index; use backtest scenarios");
            for index in &lists {
                if index.membership() == "fixed_snapshot" {
                    eprintln!("{} uses one fixed list for the entire period. Historical membership can differ.", index.index.name());
                }
            }
            let prices = Prices::read(Path::new(input))?;
            let movers: Vec<_> = Policy::all()
                .into_iter()
                .filter(|policy| {
                    options
                        .strategy
                        .as_deref()
                        .is_none_or(|name| policy.name() == name)
                })
                .map(|policy| TopMovers::new(policy, 5))
                .collect();
            anyhow::ensure!(
                !movers.is_empty(),
                "Unknown strategy; use backtest scenarios"
            );
            let strategies: Vec<&dyn Strategy> = movers
                .iter()
                .map(|strategy| strategy as &dyn Strategy)
                .collect();
            let times: Vec<_> = engine::signal_times()
                .filter(|time| options.time.is_none_or(|wanted| wanted == *time))
                .collect();
            anyhow::ensure!(
                !times.is_empty(),
                "Unknown signal time; use backtest scenarios"
            );
            engine::run(
                &lists,
                &prices,
                &strategies,
                &times,
                &options.settings,
                Path::new(output),
            )?;
            println!(
                "Saved {} scenarios to summary.csv, daily.csv and trades.csv in {output}",
                lists.len() * strategies.len() * times.len()
            );
        }
        _ => bail!("Invalid command or arguments\n{USAGE}"),
    }
    Ok(())
}

fn load_universes(dir: &str) -> Result<Vec<Universe>> {
    Index::ALL
        .into_iter()
        .map(|index| Universe::load(index, Path::new(dir)))
        .collect()
}

struct RunOptions {
    settings: Settings,
    index: Option<String>,
    time: Option<NaiveTime>,
    strategy: Option<String>,
}

impl RunOptions {
    fn parse(args: &[String]) -> Result<Self> {
        let mut result = Self {
            settings: Settings {
                cost_bps_per_side: 10.0,
                min_coverage_pct: 100.0,
            },
            index: None,
            time: None,
            strategy: None,
        };
        let mut args = args.iter().peekable();
        if args.peek().is_some_and(|arg| !arg.starts_with("--")) {
            result.settings.cost_bps_per_side = args
                .next()
                .unwrap()
                .parse()
                .context("Invalid cost bps per side")?;
        }
        if args.peek().is_some_and(|arg| !arg.starts_with("--")) {
            result.settings.min_coverage_pct = args
                .next()
                .unwrap()
                .parse()
                .context("Invalid minimum coverage percentage")?;
        }
        while let Some(flag) = args.next() {
            let value = args
                .next()
                .filter(|argument| !argument.starts_with("--"))
                .with_context(|| format!("Missing value for {flag}"))?;
            match flag.as_str() {
                "--index" => result.index = Some(value.to_ascii_lowercase()),
                "--time" => {
                    result.time = Some(
                        NaiveTime::parse_from_str(value, "%H:%M")
                            .context("Invalid signal time; expected HH:MM")?,
                    )
                }
                "--strategy" => result.strategy = Some(value.to_ascii_lowercase()),
                _ => bail!("Unknown option {flag}"),
            }
        }
        Ok(result)
    }
}
