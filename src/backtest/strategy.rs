#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    BuyGainers,
    BuyLosers,
    SellGainers,
    SellLosers,
}

impl Action {
    const ALL: [Self; 4] = [
        Self::BuyGainers,
        Self::BuyLosers,
        Self::SellGainers,
        Self::SellLosers,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::BuyGainers => "buy-gainers",
            Self::BuyLosers => "buy-losers",
            Self::SellGainers => "sell-gainers",
            Self::SellLosers => "sell-losers",
        }
    }

    pub fn is_short(self) -> bool {
        matches!(self, Self::SellGainers | Self::SellLosers)
    }

    fn ranks_gainers(self) -> bool {
        matches!(self, Self::BuyGainers | Self::SellGainers)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Policy {
    Fixed(Action),
    NiftyBias {
        bullish: Option<Action>,
        bearish: Option<Action>,
    },
}

impl Policy {
    pub fn all() -> Vec<Self> {
        let mut policies = Vec::from(Action::ALL.map(Self::Fixed));
        let actions = [
            None,
            Some(Action::BuyGainers),
            Some(Action::BuyLosers),
            Some(Action::SellGainers),
            Some(Action::SellLosers),
        ];
        for bullish in actions {
            for bearish in actions {
                if bullish.is_some() || bearish.is_some() {
                    policies.push(Self::NiftyBias { bullish, bearish });
                }
            }
        }
        policies
    }

    pub fn name(self) -> String {
        match self {
            Self::Fixed(action) => action.name().to_owned(),
            Self::NiftyBias { bullish, bearish } => {
                let name = |action: Option<Action>| action.map_or("skip", Action::name);
                format!("bias-up-{}-down-{}", name(bullish), name(bearish))
            }
        }
    }
}

pub struct Observation<'a> {
    pub symbol: &'a str,
    pub previous_close: f64,
    pub observed_price: f64,
}

pub struct Pick<'a> {
    pub symbol: &'a str,
    pub change: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    Trade(Action),
    Skip,
    MissingBias,
}

/// Strategies see only observations available at the signal time.
pub trait Strategy {
    fn slots(&self) -> usize;
    fn name(&self) -> &str;
    fn signal(&self, nifty_change: Option<f64>) -> Signal;
    fn select<'a>(&self, action: Action, market: &[Observation<'a>]) -> Vec<Pick<'a>>;
}

pub struct TopMovers {
    policy: Policy,
    name: String,
    count: usize,
}

impl TopMovers {
    pub fn new(policy: Policy, count: usize) -> Self {
        Self {
            policy,
            name: policy.name(),
            count,
        }
    }
}

impl Strategy for TopMovers {
    fn slots(&self) -> usize {
        self.count
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn signal(&self, nifty_change: Option<f64>) -> Signal {
        match (self.policy, nifty_change) {
            (Policy::Fixed(action), _) => Signal::Trade(action),
            (Policy::NiftyBias { .. }, None) => Signal::MissingBias,
            (Policy::NiftyBias { bullish, bearish }, Some(change)) => {
                let action = if change > 0.0 {
                    bullish
                } else if change < 0.0 {
                    bearish
                } else {
                    None
                };
                action.map_or(Signal::Skip, Signal::Trade)
            }
        }
    }

    fn select<'a>(&self, action: Action, market: &[Observation<'a>]) -> Vec<Pick<'a>> {
        let gainers = action.ranks_gainers();
        let mut moves: Vec<_> = market
            .iter()
            .filter_map(|observation| {
                let change = observation.observed_price / observation.previous_close - 1.0;
                let eligible = if gainers { change > 0.0 } else { change < 0.0 };
                eligible.then_some(Pick {
                    symbol: observation.symbol,
                    change,
                })
            })
            .collect();
        moves.sort_by(|a, b| {
            let order = if gainers {
                b.change.total_cmp(&a.change)
            } else {
                a.change.total_cmp(&b.change)
            };
            order.then_with(|| a.symbol.cmp(b.symbol))
        });
        moves.truncate(self.count);
        moves
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_matrix_has_every_directional_action_without_duplicate_names() {
        let policies = Policy::all();
        let names: std::collections::BTreeSet<_> =
            policies.iter().map(|policy| policy.name()).collect();
        assert_eq!(policies.len(), 28);
        assert_eq!(names.len(), 28);
        let strategy = TopMovers::new(
            Policy::NiftyBias {
                bullish: Some(Action::BuyGainers),
                bearish: Some(Action::SellLosers),
            },
            5,
        );
        assert_eq!(
            strategy.signal(Some(0.01)),
            Signal::Trade(Action::BuyGainers)
        );
        assert_eq!(
            strategy.signal(Some(-0.01)),
            Signal::Trade(Action::SellLosers)
        );
        assert_eq!(strategy.signal(Some(0.0)), Signal::Skip);
        assert_eq!(strategy.signal(None), Signal::MissingBias);
    }
}
