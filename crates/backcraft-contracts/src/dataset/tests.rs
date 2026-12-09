use super::*;
use crate::PriceKrw;
use std::str::FromStr;

fn price(value: &str) -> PriceKrw {
    PriceKrw::new(Decimal::from_str(value).expect("price decimal")).expect("price")
}

fn quantity(value: &str) -> AssetQuantity {
    AssetQuantity::new(Decimal::from_str(value).expect("quantity decimal")).expect("quantity")
}

fn amount(value: &str) -> QuoteAmount {
    QuoteAmount::new(Decimal::from_str(value).expect("amount decimal")).expect("amount")
}

/// One M5 source bar with distinct prices, volume and per-page raw witnesses.
fn row(
    market: &str,
    minute: i64,
    open: &str,
    high: &str,
    low: &str,
    close: &str,
) -> CandleObservation {
    let open_time = UtcTimestamp(
        UtcTimestamp::parse_rfc3339("2024-01-01T00:00:00Z")
            .expect("base time")
            .0
            + chrono::Duration::minutes(minute),
    );
    let candle = CandleRecord {
        market: market.into(),
        interval: CandleInterval::M5,
        open_time_utc: open_time,
        close_time_utc: UtcTimestamp(open_time.0 + CandleInterval::M5.duration()),
        open: price(open),
        high: price(high),
        low: price(low),
        close: price(close),
        volume: quantity(&format!("{}.25", minute / 5 + 1)),
        quote_turnover: amount(&format!("{}.5", 100 + minute)),
        completed: true,
    };
    let digest = observation_digest(&candle).expect("observation digest");
    CandleObservation {
        id: ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: vec![
            RawObjectId::from_seed(&format!("{market}-page-{}", minute / 30)),
            RawObjectId::from_seed("shared-page"),
        ],
        constituent_ids: Vec::new(),
    }
}

#[test]
fn resample_output_is_pinned_across_markets_targets_holes_and_partial_buckets() {
    // KRW-BTC: 00:00-00:45 with the 00:20 bar missing (a hole inside the second
    // M15 bucket) and a partial last H1 bucket (01:00 and 01:05 only).
    // KRW-ETH: one complete M15 bucket at 00:30, listed out of order.
    let rows = vec![
        row("KRW-BTC", 0, "100", "104", "99", "103"),
        row("KRW-BTC", 5, "103", "108", "102", "107"),
        row("KRW-BTC", 10, "107", "109", "101", "102"),
        row("KRW-BTC", 15, "102", "103", "95", "96"),
        row("KRW-BTC", 25, "96", "111", "96", "110"),
        row("KRW-BTC", 30, "110", "112", "109", "111"),
        row("KRW-BTC", 35, "111", "111", "100", "101"),
        row("KRW-BTC", 40, "101", "105", "100", "104"),
        row("KRW-BTC", 45, "104", "120", "104", "119"),
        row("KRW-BTC", 60, "119", "121", "118", "120"),
        row("KRW-BTC", 65, "120", "120", "90", "91"),
        row("KRW-ETH", 40, "52", "53", "50", "51"),
        row("KRW-ETH", 30, "50", "51", "49", "50"),
        row("KRW-ETH", 35, "50", "55", "50", "52"),
    ];
    let render = |target: CandleInterval| -> Vec<String> {
        resample(&rows, target)
            .expect("resample golden input")
            .iter()
            .map(|row| {
                let c = &row.candle;
                format!(
                    "{} {:?} {}..{} o={} h={} l={} c={} v={} t={} raw={} parts={} digest={} id={}",
                    c.market,
                    c.interval,
                    c.open_time_utc.0.to_rfc3339(),
                    c.close_time_utc.0.to_rfc3339(),
                    c.open.get(),
                    c.high.get(),
                    c.low.get(),
                    c.close.get(),
                    c.volume.get(),
                    c.quote_turnover.get(),
                    row.raw_object_ids.len(),
                    row.constituent_ids.len(),
                    row.content_digest.as_str(),
                    row.id.as_str(),
                )
            })
            .collect()
    };
    let expected_m15 = [
        "KRW-BTC M15 2024-01-01T00:00:00+00:00..2024-01-01T00:15:00+00:00 o=100 h=109 l=99 c=102 v=6.75 t=316.5 raw=2 parts=3 digest=dc5bc4155de68a247fd879f06f41f553094b92c5dbf5a11ea40c37a5205d143c id=obs-5c93b199ad0eefc1bffa7142c89a963d22b92feb0c9a074b776def4a0a35bb45",
        "KRW-BTC M15 2024-01-01T00:15:00+00:00..2024-01-01T00:30:00+00:00 o=102 h=111 l=95 c=110 v=10.50 t=241.0 raw=2 parts=2 digest=895d8254677123ff9d13b309ce829aa4ba44e29b18c701836e585f3345f4041a id=obs-1d1b683e84b09b07f9075e97a37e6b1b3c9c5a179e74b513f83fe5c032ac20a6",
        "KRW-BTC M15 2024-01-01T00:30:00+00:00..2024-01-01T00:45:00+00:00 o=110 h=112 l=100 c=104 v=24.75 t=406.5 raw=2 parts=3 digest=42254c1fbeafd32871f4ea68f9600c9f6a40ec86379ff2c9bcee3104e3bee5eb id=obs-cb684c3f01d604bc251619ee8067ee0fdafb7ec103acedb2e0691f32823023e3",
        "KRW-BTC M15 2024-01-01T00:45:00+00:00..2024-01-01T01:00:00+00:00 o=104 h=120 l=104 c=119 v=10.25 t=145.5 raw=2 parts=1 digest=b08bc64634e243cc6013602f7f94f366450b79ea19565c8e98d6f07cc5ff042d id=obs-582cdb267aaa62181ffbc5f08d92ad25037da29514618af4f7808558bd80d513",
        "KRW-BTC M15 2024-01-01T01:00:00+00:00..2024-01-01T01:15:00+00:00 o=119 h=121 l=90 c=91 v=27.50 t=326.0 raw=2 parts=2 digest=535f592923ec03458506b3967d76f994ad0f0ffbd812dc3273abd317a129e602 id=obs-5916ba6e63e716a371d571c19d500b8db1531b4507e76e8752ba0c415443d200",
        "KRW-ETH M15 2024-01-01T00:30:00+00:00..2024-01-01T00:45:00+00:00 o=50 h=55 l=49 c=51 v=24.75 t=406.5 raw=2 parts=3 digest=80a80ec31383518d09278572956251051f373c7b1e628c9e221c335f010f08aa id=obs-3d3fe32cc419eeb793e37b2a9384a676a687447afbd919e52aa7ead787e2b088",
    ];
    let expected_h1 = [
        "KRW-BTC H1 2024-01-01T00:00:00+00:00..2024-01-01T01:00:00+00:00 o=100 h=120 l=95 c=119 v=52.25 t=1109.5 raw=3 parts=9 digest=a9b7ecb870fe89da217be823e2d7d6c36bf6777a0ef2e6baffbcfc4d11ae49ba id=obs-e866de6ce37944ede8df4d4e10c95e962ad6145219d177ac5f7f3fb75ef20ee1",
        "KRW-BTC H1 2024-01-01T01:00:00+00:00..2024-01-01T02:00:00+00:00 o=119 h=121 l=90 c=91 v=27.50 t=326.0 raw=2 parts=2 digest=682ba6fa5d1f2341a992340d82b7a615d01d6c7acfe30b60f2e341b1ef55a610 id=obs-e339da9a7a09fb3452b07065b9689571ef5c39ba0d9f9d098fad078879eca253",
        "KRW-ETH H1 2024-01-01T00:00:00+00:00..2024-01-01T01:00:00+00:00 o=50 h=55 l=49 c=51 v=24.75 t=406.5 raw=2 parts=3 digest=ecb4ad2fffc16f873538d33e10c10cd9d6a7cdb205b3b731307aa6727bba3361 id=obs-dab683136205282becd2fa4298865df7a9ce3d7901fd9efa96b70dfabd1c2250",
    ];
    assert_eq!(render(CandleInterval::M15), expected_m15);
    assert_eq!(render(CandleInterval::H1), expected_h1);
    let eth = resample(&rows, CandleInterval::H1).expect("resample golden input");
    assert_eq!(
        eth[2].constituent_ids,
        [&rows[12], &rows[13], &rows[11]].map(|row| row.id.clone())
    );
}
