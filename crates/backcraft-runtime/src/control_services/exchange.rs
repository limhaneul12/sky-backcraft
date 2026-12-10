//! The control services of one exchange service.

use super::{LiveOrderControlService, TradingControlService};
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_upbit::upbit::{ExchangeControllers, UpbitExchangeService};

/// The trading-control and live-order control services of one exchange
/// service, built from the controllers its constructor returned.
///
/// This is the one place outside the job runtime's start-up where the
/// controllers enter the runtime. The services keep them; nothing here hands a
/// controller back.
#[derive(Clone)]
pub struct ExchangeControlServices {
    trading: TradingControlService,
    live_order: LiveOrderControlService,
}

impl ExchangeControlServices {
    #[must_use]
    pub fn new(
        database: DatabaseHandle,
        exchange: &UpbitExchangeService,
        controllers: &ExchangeControllers,
    ) -> Self {
        let mut trading = TradingControlService::production_with_policy(
            database.clone(),
            controllers.risk(),
            exchange.exchange_read_mode(),
            exchange.live_execution_policy(),
        );
        if let Some(gate) = exchange.live_order_send_gate() {
            trading = trading.with_live_order_send_gate(gate);
        }
        if let Some(send) = controllers.send() {
            trading = trading.with_live_order_send_control(send);
        }
        let live_order = LiveOrderControlService::new(
            database,
            exchange.live_execution_policy(),
            controllers.send(),
            exchange.exchange_read_mode(),
        );
        Self {
            trading,
            live_order,
        }
    }

    #[must_use]
    pub fn trading(&self) -> &TradingControlService {
        &self.trading
    }

    #[must_use]
    pub fn live_order(&self) -> &LiveOrderControlService {
        &self.live_order
    }

    #[must_use]
    pub fn into_parts(self) -> (TradingControlService, LiveOrderControlService) {
        (self.trading, self.live_order)
    }
}
