//! Episode accounting: open/close episodes on fills, account marks and the
//! running episode statistics recorded into episode records.

use super::accounting::{
    Account, aggregate_identity_within_tolerance, checked_add, checked_div, checked_mul,
    checked_sub,
};
use super::execution::PlannedFill;
use super::{EPISODE_SAMPLING, EngineState};
use backcraft_contracts::{
    AccountMark, AssetQuantity, CandleObservation, EpisodeId, EpisodeRecord, EpisodeStatus, FillId,
    LabError, MarkKind, ObservationId, OrderId, PriceKrw, QuoteAmount, ReasonCode, RunId, Side,
    UtcTimestamp, Weight,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

impl EngineState {
    pub(super) fn ensure_episode(
        &mut self,
        fill: &PlannedFill,
        bar: &CandleObservation,
        opened_at: UtcTimestamp,
    ) -> Result<EpisodeId, LabError> {
        if let Some(episode) = &self.active_episode {
            return Ok(episode.id.clone());
        }
        if fill.side != Side::Buy || !self.account.qty().is_zero() {
            return Err(LabError::AccountingInvariant(
                "sell fill has no open episode".into(),
            ));
        }
        let start_equity = self.account.mark(fill.price)?.equity;
        let id = EpisodeId::from_seed(&format!(
            "model:{}:episode:entry-bar:{}",
            self.model_id, bar.id
        ));
        self.active_episode = Some(ActiveEpisode::new(id.clone(), opened_at, start_equity));
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_episode(
        &mut self,
        fill: &PlannedFill,
        fill_id: FillId,
        order_id: OrderId,
        removed_basis: Decimal,
        realized: Decimal,
        before_qty: Decimal,
        exit_reason: ReasonCode,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        let episode = self.active_episode.as_mut().ok_or_else(|| {
            LabError::AccountingInvariant("fill did not resolve an episode".into())
        })?;
        episode.record_fill(fill, fill_id, order_id, removed_basis, realized, at)?;
        episode.sample_qty(before_qty, at)?;
        episode.max_qty = episode.max_qty.max(self.account.qty());
        episode.sample_qty(self.account.qty(), at)?;
        let marked = self.account.mark(fill.price)?;
        episode.sample_pnl(
            checked_sub(
                checked_add(
                    episode.realized,
                    marked.gross_unrealized,
                    "episode gross path",
                )?,
                episode.fees,
                "episode net path",
            )?,
            at,
        )?;
        if self.account.qty().is_zero() {
            let mut closed = self.active_episode.take().ok_or_else(|| {
                LabError::AccountingInvariant("closed episode disappeared".into())
            })?;
            closed.closed_at = Some(at);
            closed.exit_reason = Some(exit_reason);
            let record = closed.record(
                &self.run_id,
                &self.model_id,
                &self.market,
                &self.account,
                fill.price,
            )?;
            self.push_episode_record(record)?;
        }
        Ok(())
    }

    /// Record one mark-to-market of the account.
    ///
    /// # Errors
    /// Propagates checked-arithmetic, marking and capacity failures.
    pub fn push_mark(
        &mut self,
        kind: MarkKind,
        price: PriceKrw,
        source_bar_id: ObservationId,
        target: Weight,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        self.ensure_capacity(1)?;
        let marked = self.account.mark(price)?;
        if let Some(episode) = &mut self.active_episode {
            episode.sample_qty(self.account.qty(), at)?;
            episode.sample_pnl(
                checked_sub(
                    checked_add(
                        episode.realized,
                        marked.gross_unrealized,
                        "episode gross path",
                    )?,
                    episode.fees,
                    "episode net path",
                )?,
                at,
            )?;
        }
        let context = self.next_context(at)?;
        self.marks.push(AccountMark {
            context,
            kind,
            state: self.account.state()?,
            mark_price: price,
            source_bar_id,
            position_value: QuoteAmount::new(marked.position_value)?,
            gross_unrealized: backcraft_contracts::SignedAmount::new(marked.gross_unrealized)?,
            equity: QuoteAmount::new(marked.equity)?,
            target_weight: target,
            actual_weight: Weight::new(marked.actual_weight)?,
            peak_equity: QuoteAmount::new(marked.peak_equity)?,
            drawdown: Weight::new(marked.drawdown)?,
        });
        Ok(())
    }

    pub(super) fn finish_episode(
        &mut self,
        price: PriceKrw,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        if let Some(mut episode) = self.active_episode.take() {
            episode.sample_qty(self.account.qty(), at)?;
            let record = episode.record(
                &self.run_id,
                &self.model_id,
                &self.market,
                &self.account,
                price,
            )?;
            self.push_episode_record(record)?;
        }
        Ok(())
    }

    fn push_episode_record(&mut self, record: EpisodeRecord) -> Result<(), LabError> {
        self.ensure_capacity(1)?;
        self.record_count += 1;
        self.episodes.push(record);
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ActiveEpisode {
    pub(crate) id: EpisodeId,
    pub(crate) opened_at: UtcTimestamp,
    pub(crate) closed_at: Option<UtcTimestamp>,
    pub(crate) fill_ids: Vec<FillId>,
    pub(crate) order_ids: Vec<OrderId>,
    pub(crate) buy_notional: Decimal,
    pub(crate) buy_qty: Decimal,
    pub(crate) sell_notional: Decimal,
    pub(crate) sell_qty: Decimal,
    pub(crate) removed_basis: Decimal,
    pub(crate) max_qty: Decimal,
    pub(crate) quantity_seconds: Decimal,
    pub(crate) last_qty: Decimal,
    pub(crate) last_sample_at: UtcTimestamp,
    pub(crate) realized: Decimal,
    pub(crate) fees: Decimal,
    pub(crate) start_equity: Decimal,
    pub(crate) mae: Decimal,
    pub(crate) mfe: Decimal,
    pub(crate) mae_at: UtcTimestamp,
    pub(crate) mfe_at: UtcTimestamp,
    pub(crate) exit_reason: Option<ReasonCode>,
    pub(crate) decision_marks_since_open: u64,
    #[serde(default)]
    pub(crate) episode_fill_count: u64,
    #[serde(default)]
    pub(crate) episode_buy_fill_count: u64,
    #[serde(default)]
    pub(crate) episode_sell_fill_count: u64,
    #[serde(default)]
    pub(crate) running_qty: Decimal,
    #[serde(default)]
    pub(crate) allocated_entry_fee: Decimal,
    #[serde(default)]
    pub(crate) allocated_embedded_cost: Decimal,
    #[serde(default)]
    pub(crate) last_fill_price: Option<PriceKrw>,
    #[serde(default)]
    pub(crate) last_fill_qty: Option<AssetQuantity>,
    #[serde(default)]
    pub(crate) last_fill_at: Option<UtcTimestamp>,
    #[serde(default)]
    pub(crate) last_fill_side: Option<Side>,
    #[serde(default)]
    pub(crate) running_peak_price: Option<PriceKrw>,
}

impl ActiveEpisode {
    fn new(id: EpisodeId, opened_at: UtcTimestamp, start_equity: Decimal) -> Self {
        Self {
            id,
            opened_at,
            closed_at: None,
            fill_ids: Vec::new(),
            order_ids: Vec::new(),
            buy_notional: Decimal::ZERO,
            buy_qty: Decimal::ZERO,
            sell_notional: Decimal::ZERO,
            sell_qty: Decimal::ZERO,
            removed_basis: Decimal::ZERO,
            max_qty: Decimal::ZERO,
            quantity_seconds: Decimal::ZERO,
            last_qty: Decimal::ZERO,
            last_sample_at: opened_at,
            realized: Decimal::ZERO,
            fees: Decimal::ZERO,
            start_equity,
            mae: Decimal::ZERO,
            mfe: Decimal::ZERO,
            mae_at: opened_at,
            mfe_at: opened_at,
            exit_reason: None,
            decision_marks_since_open: 0,
            episode_fill_count: 0,
            episode_buy_fill_count: 0,
            episode_sell_fill_count: 0,
            running_qty: Decimal::ZERO,
            allocated_entry_fee: Decimal::ZERO,
            allocated_embedded_cost: Decimal::ZERO,
            last_fill_price: None,
            last_fill_qty: None,
            last_fill_at: None,
            last_fill_side: None,
            running_peak_price: None,
        }
    }

    fn record_fill(
        &mut self,
        fill: &PlannedFill,
        fill_id: FillId,
        order_id: OrderId,
        removed_basis: Decimal,
        realized: Decimal,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        let expected_count = u64::try_from(self.fill_ids.len()).map_err(|_| {
            LabError::AccountingInvariant("episode fill_ids length exceeds u64".into())
        })?;
        if self.episode_fill_count != expected_count {
            return Err(LabError::AccountingInvariant(
                "active episode fill counter desynchronized from fill_ids".into(),
            ));
        }
        let next_count = self
            .episode_fill_count
            .checked_add(1)
            .ok_or_else(|| LabError::AccountingInvariant("episode fill counter overflow".into()))?;
        let next_fees = checked_add(self.fees, fill.fee.get(), "episode fees")?;
        let next_realized = checked_add(self.realized, realized, "episode realized")?;
        match fill.side {
            Side::Buy => self.record_buy_fill(fill)?,
            Side::Sell => self.record_sell_fill(fill, removed_basis)?,
        }
        self.fill_ids.push(fill_id);
        self.order_ids.push(order_id);
        self.fees = next_fees;
        self.realized = next_realized;
        self.episode_fill_count = next_count;
        self.last_fill_price = Some(fill.price);
        self.last_fill_qty = Some(fill.qty);
        self.last_fill_at = Some(at);
        self.last_fill_side = Some(fill.side);
        Ok(())
    }

    fn record_buy_fill(&mut self, fill: &PlannedFill) -> Result<(), LabError> {
        let next_buy_count = self.episode_buy_fill_count.checked_add(1).ok_or_else(|| {
            LabError::AccountingInvariant("episode buy fill counter overflow".into())
        })?;
        let next_buy_notional =
            checked_add(self.buy_notional, fill.notional.get(), "episode buys")?;
        let next_buy_qty = checked_add(self.buy_qty, fill.qty.get(), "episode buy quantity")?;
        let next_running_qty = checked_add(self.running_qty, fill.qty.get(), "episode buy qty")?;
        let next_allocated_fee = checked_add(
            self.allocated_entry_fee,
            fill.fee.get(),
            "episode allocated entry fee",
        )?;
        let fill_embedded = checked_mul(
            fill.price_cost_attribution.max(Decimal::ZERO),
            fill.qty.get(),
            "episode buy embedded cost",
        )?;
        let next_allocated_embedded = checked_add(
            self.allocated_embedded_cost,
            fill_embedded,
            "episode allocated embedded cost",
        )?;
        self.buy_notional = next_buy_notional;
        self.buy_qty = next_buy_qty;
        self.episode_buy_fill_count = next_buy_count;
        self.running_qty = next_running_qty;
        self.allocated_entry_fee = next_allocated_fee;
        self.allocated_embedded_cost = next_allocated_embedded;
        self.running_peak_price = Some(
            self.running_peak_price
                .map_or(fill.price, |peak| peak.max(fill.price)),
        );
        Ok(())
    }

    fn record_sell_fill(
        &mut self,
        fill: &PlannedFill,
        removed_basis: Decimal,
    ) -> Result<(), LabError> {
        let next_sell_count = self.episode_sell_fill_count.checked_add(1).ok_or_else(|| {
            LabError::AccountingInvariant("episode sell fill counter overflow".into())
        })?;
        let next_sell_notional =
            checked_add(self.sell_notional, fill.notional.get(), "episode sells")?;
        let next_sell_qty = checked_add(self.sell_qty, fill.qty.get(), "episode sell quantity")?;
        let next_removed_basis =
            checked_add(self.removed_basis, removed_basis, "episode removed basis")?;
        let sell_qty = fill.qty.get();
        let (next_running_qty, next_allocated_fee, next_allocated_embedded) =
            if sell_qty >= self.running_qty {
                (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO)
            } else {
                let rem_qty = checked_sub(self.running_qty, sell_qty, "episode remaining qty")?;
                let ratio = checked_div(rem_qty, self.running_qty, "episode retain ratio")?;
                let ret_fee = checked_mul(self.allocated_entry_fee, ratio, "retained entry fee")?;
                let ret_emb = checked_mul(
                    self.allocated_embedded_cost,
                    ratio,
                    "retained embedded cost",
                )?;
                (rem_qty, ret_fee, ret_emb)
            };
        self.sell_notional = next_sell_notional;
        self.sell_qty = next_sell_qty;
        self.removed_basis = next_removed_basis;
        self.episode_sell_fill_count = next_sell_count;
        self.running_qty = next_running_qty;
        self.allocated_entry_fee = next_allocated_fee;
        self.allocated_embedded_cost = next_allocated_embedded;
        Ok(())
    }

    fn sample_qty(&mut self, qty: Decimal, at: UtcTimestamp) -> Result<(), LabError> {
        let seconds = (at.0 - self.last_sample_at.0).num_seconds();
        if seconds < 0 {
            return Err(LabError::AccountingInvariant(
                "episode samples moved backward in time".into(),
            ));
        }
        self.quantity_seconds = checked_add(
            self.quantity_seconds,
            checked_mul(self.last_qty, Decimal::from(seconds), "quantity seconds")?,
            "episode quantity seconds",
        )?;
        self.last_qty = qty;
        self.last_sample_at = at;
        self.max_qty = self.max_qty.max(qty);
        Ok(())
    }

    fn sample_pnl(&mut self, pnl: Decimal, at: UtcTimestamp) -> Result<(), LabError> {
        if at < self.opened_at {
            return Err(LabError::AccountingInvariant(
                "episode pnl sample predates entry".into(),
            ));
        }
        if pnl < self.mae {
            self.mae = pnl;
            self.mae_at = at;
        }
        if pnl > self.mfe {
            self.mfe = pnl;
            self.mfe_at = at;
        }
        Ok(())
    }

    fn record(
        self,
        run_id: &RunId,
        model_id: &backcraft_contracts::ModelId,
        market: &backcraft_contracts::MarketId,
        account: &Account,
        mark_price: PriceKrw,
    ) -> Result<EpisodeRecord, LabError> {
        let end = self.closed_at.unwrap_or(self.last_sample_at);
        let holding_seconds = u64::try_from((end.0 - self.opened_at.0).num_seconds())
            .map_err(|_| LabError::AccountingInvariant("negative episode duration".into()))?;
        let average_qty = if holding_seconds == 0 {
            account.qty()
        } else {
            checked_div(
                self.quantity_seconds,
                Decimal::from(holding_seconds),
                "average quantity",
            )?
        };
        let marked_unrealized = checked_sub(
            checked_mul(account.qty(), mark_price.get(), "episode terminal value")?,
            account.state()?.price_basis.get(),
            "episode marked unrealized",
        )?;
        let net = checked_sub(self.realized, self.fees, "episode net realized")?;
        let recomputed_realized = checked_sub(
            self.sell_notional,
            self.removed_basis,
            "episode recomputed realized",
        )?;
        let realized_residual = checked_sub(
            recomputed_realized,
            self.realized,
            "episode realized residual",
        )?;
        if !aggregate_identity_within_tolerance(recomputed_realized, self.realized)? {
            return Err(LabError::AccountingInvariant(format!(
                "episode sell proceeds and removed basis do not reconcile: sell_notional={}, removed_basis={}, recomputed_realized={recomputed_realized}, accumulated_realized={}, residual={realized_residual}, fees={}",
                self.sell_notional, self.removed_basis, self.realized, self.fees,
            )));
        }
        let adverse_fraction = checked_div(self.mae, self.start_equity, "episode MAE percent")?;
        let favorable_fraction = checked_div(self.mfe, self.start_equity, "episode MFE percent")?;
        let final_path = checked_sub(
            checked_add(self.realized, marked_unrealized, "episode final gross")?,
            self.fees,
            "episode final net",
        )?;
        Ok(EpisodeRecord {
            episode_id: self.id,
            run_id: run_id.clone(),
            model_id: model_id.clone(),
            market: market.clone(),
            status: if self.closed_at.is_some() {
                EpisodeStatus::Closed
            } else {
                EpisodeStatus::Open
            },
            opened_at: self.opened_at,
            closed_at: self.closed_at,
            fill_ids: self.fill_ids,
            order_ids: self.order_ids,
            buy_vwap: PriceKrw::new(checked_div(self.buy_notional, self.buy_qty, "buy VWAP")?)?,
            sell_vwap: if self.sell_qty.is_zero() {
                None
            } else {
                Some(PriceKrw::new(checked_div(
                    self.sell_notional,
                    self.sell_qty,
                    "sell VWAP",
                )?)?)
            },
            max_qty: AssetQuantity::new(self.max_qty)?,
            time_weighted_avg_qty: AssetQuantity::new(average_qty)?,
            holding_seconds,
            realized_price_pnl: backcraft_contracts::SignedAmount::new(self.realized)?,
            fees: QuoteAmount::new(self.fees)?,
            net_realized: backcraft_contracts::SignedAmount::new(net)?,
            residual_basis: account.state()?.price_basis,
            residual_qty: AssetQuantity::new(account.qty())?,
            marked_unrealized: backcraft_contracts::SignedAmount::new(marked_unrealized)?,
            exit_reason: self.exit_reason,
            start_equity: QuoteAmount::new(self.start_equity)?,
            mae_amount: backcraft_contracts::SignedAmount::new(self.mae)?,
            mfe_amount: backcraft_contracts::SignedAmount::new(self.mfe)?,
            mae_pct_of_start_equity: backcraft_contracts::SignedAmount::new(adverse_fraction)?,
            mfe_pct_of_start_equity: backcraft_contracts::SignedAmount::new(favorable_fraction)?,
            time_to_mae_seconds: u64::try_from((self.mae_at.0 - self.opened_at.0).num_seconds())
                .map_err(|_| LabError::AccountingInvariant("negative MAE time".into()))?,
            time_to_mfe_seconds: u64::try_from((self.mfe_at.0 - self.opened_at.0).num_seconds())
                .map_err(|_| LabError::AccountingInvariant("negative MFE time".into()))?,
            sampling_definition: EPISODE_SAMPLING.into(),
            exit_peak_giveback: QuoteAmount::new((self.mfe - final_path).max(Decimal::ZERO))?,
        })
    }
}
