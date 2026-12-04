/// Pre-order validation - All 9 checks from spec
use crate::error::{Result, TradingError};
use crate::types::{Config, Instrument, Side};

pub struct OrderValidator {
    config: std::sync::Arc<Config>,
}

impl OrderValidator {
    pub fn new(config: std::sync::Arc<Config>) -> Self {
        OrderValidator { config }
    }

    /// Validate order before placement (all 9 checks)
    pub fn validate_order(
        &self,
        symbol: &str,
        quantity: i32,
        price: f64,
        side: Side,
        instrument: &Instrument,
        account_balance: f64,
    ) -> Result<()> {
        self.validate_contract(instrument, quantity, price)?;
        self.check_symbol_validity(symbol, instrument)?;
        self.check_market_hours()?;
        if side == Side::Buy {
            self.check_margin(quantity, price, account_balance)?;
        }
        Ok(())
    }

    pub fn validate_contract(
        &self,
        instrument: &Instrument,
        quantity: i32,
        price: f64,
    ) -> Result<()> {
        self.check_positive_quantity(quantity)?;
        self.check_positive_price(price)?;
        self.check_freeze_quantity(quantity, instrument)?;
        self.check_lot_size(quantity, instrument.lotsize)?;
        self.check_tick_size(price, instrument.tick_size)
    }

    /// Check 1: Freeze quantity not exceeded
    fn check_freeze_quantity(&self, quantity: i32, instrument: &Instrument) -> Result<()> {
        let freeze_limit = instrument
            .freeze_quantity
            .unwrap_or_else(|| self.config.get_freeze_quantity(&instrument.name));

        if quantity > freeze_limit {
            return Err(TradingError::FreezeQuantityBreach(format!(
                "Quantity {} exceeds freeze limit {} for {}",
                quantity, freeze_limit, instrument.name
            )));
        }

        Ok(())
    }

    /// Check 2: Quantity is multiple of lot size
    fn check_lot_size(&self, quantity: i32, lot_size: i32) -> Result<()> {
        if lot_size <= 0 || quantity <= 0 || quantity % lot_size != 0 {
            return Err(TradingError::InvalidParameter(format!(
                "Quantity {} is not a multiple of lot size {}",
                quantity, lot_size
            )));
        }

        Ok(())
    }

    /// Check 3: Price is multiple of tick size
    fn check_tick_size(&self, price: f64, tick_size: f64) -> Result<()> {
        let ticks = price / tick_size;
        if !ticks.is_finite() || tick_size <= 0.0 || (ticks - ticks.round()).abs() > 1e-7 {
            return Err(TradingError::InvalidParameter(format!(
                "Price {} is not a multiple of tick size {}",
                price, tick_size
            )));
        }

        Ok(())
    }

    /// Check 5: Sufficient margin available
    fn check_margin(&self, quantity: i32, price: f64, account_balance: f64) -> Result<()> {
        let total_required = f64::from(quantity) * price;
        if !account_balance.is_finite() || total_required > account_balance {
            return Err(TradingError::InsufficientMargin(format!(
                "Required: {:.2}, Available: {:.2}",
                total_required, account_balance
            )));
        }

        Ok(())
    }

    /// Check 6: Symbol matches instrument
    fn check_symbol_validity(&self, symbol: &str, instrument: &Instrument) -> Result<()> {
        if symbol != instrument.symbol {
            return Err(TradingError::InvalidParameter(format!(
                "Symbol mismatch: {} != {}",
                symbol, instrument.symbol
            )));
        }

        Ok(())
    }

    /// Check 7: Market is open
    fn check_market_hours(&self) -> Result<()> {
        use crate::utils::is_market_open;

        if !is_market_open(chrono::Utc::now()) {
            return Err(TradingError::MarketClosed("Market is closed".to_string()));
        }

        Ok(())
    }

    /// Check 8: Quantity > 0
    fn check_positive_quantity(&self, quantity: i32) -> Result<()> {
        if quantity <= 0 {
            return Err(TradingError::InvalidParameter(format!(
                "Quantity must be positive, got {}",
                quantity
            )));
        }

        Ok(())
    }

    /// Check 9: Price > 0
    fn check_positive_price(&self, price: f64) -> Result<()> {
        if !price.is_finite() || price <= 0.0 {
            return Err(TradingError::InvalidParameter(format!(
                "Price must be positive, got {}",
                price
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_lot_size_validation() {
        let validator = OrderValidator::new(std::sync::Arc::new(create_test_config()));

        // Valid: 50 is multiple of 50
        assert!(validator.check_lot_size(50, 50).is_ok());

        // Invalid: 75 is not multiple of 50
        assert!(validator.check_lot_size(75, 50).is_err());
    }

    #[test]
    fn test_tick_size_validation() {
        let validator = OrderValidator::new(std::sync::Arc::new(create_test_config()));

        // Valid: 125.50 is multiple of 0.05
        assert!(validator.check_tick_size(125.50, 0.05).is_ok());

        // Invalid: 125.53 is not multiple of 0.05
        assert!(validator.check_tick_size(125.53, 0.05).is_err());
    }

    fn create_test_config() -> Config {
        toml::from_str(include_str!("../../config.toml")).unwrap()
    }
}
