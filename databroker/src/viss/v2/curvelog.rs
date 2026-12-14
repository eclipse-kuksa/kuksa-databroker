/********************************************************************************
 * Copyright (c) 2026 Contributors to the Eclipse Foundation
 *
 * See the NOTICE file(s) distributed with this work for additional
 * information regarding copyright ownership.
 *
 * This program and the accompanying materials are made available under the
 * terms of the Apache License 2.0 which is available at
 * http://www.apache.org/licenses/LICENSE-2.0
 *
 * SPDX-License-Identifier: Apache-2.0
 ********************************************************************************/

//! VISS v2 curve logging subscription filter.
//!
//! A subscriber asks for
//! `{"type": "curvelog", "parameter": {"maxerr": "0.5", "bufsize": "100"}}`
//! and receives only the samples needed so that every raw sample lies within
//! `maxerr` of the straight lines joining the samples that were sent.
//!
//! Samples are collected per path. Once `bufsize` new samples have arrived
//! they are reduced with Ramer-Douglas-Peucker (vertical distance, so `maxerr`
//! is in the signal's own unit) and the kept samples are sent in one
//! notification, each with its original timestamp. The first sample of a
//! subscription is sent straight away. The last sample of each buffer is
//! always kept and becomes the fixed start of the next buffer, which is what
//! keeps the error bound across buffer boundaries.
//!
//! Non-numeric values (bool, string, arrays) are passed through unchanged.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::{Stream, StreamExt};

use super::types::{
    Data, DataObject, DataPoint, DataSeries, Error, SubscriptionErrorEvent, SubscriptionEvent,
    SubscriptionId, Timestamp,
};
use crate::broker;
use crate::types::DataValue;

/// Largest buffer a subscriber can ask for. Larger requests are reduced to
/// this, as in the COVESA VISSR reference server.
pub const MAX_BUFSIZE: usize = 240;

/// Broker channel capacity for curvelog subscriptions. The default keeps only
/// the latest update, which would drop samples during bursts and break the
/// `maxerr` bound. If the subscriber still falls behind, the bound holds only
/// for the samples that reached the filter.
pub const BROKER_BUFFER_SIZE: usize = 4 * MAX_BUFSIZE;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvelogParams {
    maxerr: f64,
    bufsize: usize,
}

impl CurvelogParams {
    /// Checks the requested filter parameters.
    ///
    /// `maxerr` must be a finite number >= 0 and `bufsize` a whole number >= 1.
    /// A `bufsize` above [`MAX_BUFSIZE`] is reduced to it.
    pub fn new(maxerr: f64, bufsize: f64) -> Result<Self, Error> {
        if !maxerr.is_finite() || maxerr < 0.0 {
            return Err(Error::BadRequest {
                msg: Some("curvelog maxerr must be a number >= 0".to_owned()),
            });
        }
        if !bufsize.is_finite() || bufsize < 1.0 || bufsize.fract() != 0.0 {
            return Err(Error::BadRequest {
                msg: Some("curvelog bufsize must be a whole number >= 1".to_owned()),
            });
        }
        Ok(Self {
            maxerr,
            bufsize: (bufsize as usize).min(MAX_BUFSIZE),
        })
    }
}

struct Sample<T> {
    /// Seconds since the Unix epoch.
    time: f64,
    value: f64,
    /// `None` once the sample has been sent (the anchor).
    item: Option<T>,
}

/// Curve logging state for one signal.
///
/// `T` is whatever should be handed back for a kept sample; the stream
/// adapter uses the VISS datapoint so its value and timestamp go out unchanged.
pub(crate) struct CurveLogger<T> {
    params: CurvelogParams,
    /// The anchor (last sample sent) followed by samples not yet reduced.
    window: Vec<Sample<T>>,
}

impl<T> CurveLogger<T> {
    pub fn new(params: CurvelogParams) -> Self {
        Self {
            params,
            window: Vec::with_capacity(params.bufsize + 1),
        }
    }

    /// Adds one sample and returns the samples to send now, oldest first.
    pub fn push(&mut self, time: f64, value: f64, item: T) -> Vec<T> {
        if self.window.is_empty() {
            self.window.push(Sample {
                time,
                value,
                item: None,
            });
            return vec![item];
        }
        self.window.push(Sample {
            time,
            value,
            item: Some(item),
        });
        if self.window.len() > self.params.bufsize {
            self.reduce()
        } else {
            Vec::new()
        }
    }

    /// Reduces and returns whatever has not been sent yet, e.g. when the
    /// subscription ends.
    pub fn flush(&mut self) -> Vec<T> {
        if self.window.len() > 1 {
            self.reduce()
        } else {
            Vec::new()
        }
    }

    fn reduce(&mut self) -> Vec<T> {
        let keep = rdp_keep(&self.window, self.params.maxerr);
        // The last sample is always kept, sent now, and becomes the next anchor.
        let last = self.window.len() - 1;
        let mut out = Vec::new();
        for (i, sample) in self.window.iter_mut().enumerate() {
            if keep[i] {
                out.extend(sample.item.take());
            }
        }
        self.window.swap(0, last);
        self.window.truncate(1);
        out
    }
}

/// Ramer-Douglas-Peucker on `samples` with both ends kept. Returns which
/// samples to keep.
fn rdp_keep<T>(samples: &[Sample<T>], maxerr: f64) -> Vec<bool> {
    let mut keep = vec![false; samples.len()];
    let (Some(first), Some(last)) = (keep.first_mut(), samples.len().checked_sub(1)) else {
        return keep;
    };
    *first = true;
    keep[last] = true;

    let mut segments = vec![(0, last)];
    while let Some((start, end)) = segments.pop() {
        let mut worst: Option<(usize, f64)> = None;
        for i in (start + 1)..end {
            let error = vertical_error(&samples[start], &samples[end], &samples[i]);
            if worst.is_none_or(|(_, e)| error > e) {
                worst = Some((i, error));
            }
        }
        if let Some((i, error)) = worst {
            if error > maxerr {
                keep[i] = true;
                segments.push((start, i));
                segments.push((i, end));
            }
        }
    }
    keep
}

/// Distance in value between `p` and the line from `a` to `b` at `p`'s time.
fn vertical_error<T>(a: &Sample<T>, b: &Sample<T>, p: &Sample<T>) -> f64 {
    let span = b.time - a.time;
    if span <= 0.0 {
        // Timestamps did not advance; the line is undefined, so measure
        // against the nearer end value.
        return (p.value - a.value).abs().min((p.value - b.value).abs());
    }
    let predicted = a.value + (b.value - a.value) * (p.time - a.time) / span;
    (p.value - predicted).abs()
}

fn numeric(value: &DataValue) -> Option<f64> {
    match value {
        DataValue::Int32(v) => Some(f64::from(*v)),
        DataValue::Int64(v) => Some(*v as f64),
        DataValue::Uint32(v) => Some(f64::from(*v)),
        DataValue::Uint64(v) => Some(*v as f64),
        DataValue::Float(v) => Some(f64::from(*v)),
        DataValue::Double(v) => Some(*v),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

/// Seconds since the Unix epoch at millisecond resolution, the precision VISS
/// timestamps are sent with. Reducing on the same timestamps clients receive
/// keeps the error bound true for the signal they rebuild.
fn seconds(ts: SystemTime) -> f64 {
    match ts.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as f64 / 1000.0,
        Err(e) => -(e.duration().as_millis() as f64) / 1000.0,
    }
}

fn now() -> Timestamp {
    SystemTime::now().into()
}

/// Applies the curvelog filter to a broker subscription stream.
pub fn apply_curvelog_filter(
    subscription_id: SubscriptionId,
    stream: impl Stream<Item = Option<broker::EntryUpdates>> + Send + 'static,
    params: CurvelogParams,
) -> impl Stream<Item = Result<SubscriptionEvent, SubscriptionErrorEvent>> + Send + 'static {
    async_stream::stream! {
        let mut loggers: HashMap<String, CurveLogger<DataPoint>> = HashMap::new();
        tokio::pin!(stream);

        while let Some(item) = stream.next().await {
            let Some(entry_updates) = item else {
                // The provider is gone.
                yield Err(SubscriptionErrorEvent {
                    subscription_id: subscription_id.clone(),
                    error: Error::ServiceUnavailable,
                    ts: now(),
                });
                continue;
            };
            if entry_updates.updates.is_empty() {
                yield Err(SubscriptionErrorEvent {
                    subscription_id: subscription_id.clone(),
                    error: Error::InternalServerError,
                    ts: now(),
                });
                continue;
            }
            for update in entry_updates.updates {
                let (Some(path), Some(datapoint)) = (update.update.path, update.update.datapoint)
                else {
                    yield Err(SubscriptionErrorEvent {
                        subscription_id: subscription_id.clone(),
                        error: Error::InternalServerError,
                        ts: now(),
                    });
                    continue;
                };

                let Some(value) = numeric(&datapoint.value) else {
                    yield Ok(SubscriptionEvent {
                        subscription_id: subscription_id.clone(),
                        data: Data::Object(DataObject {
                            path: path.into(),
                            dp: datapoint.into(),
                        }),
                        ts: now(),
                    });
                    continue;
                };

                let time = seconds(datapoint.ts);
                let kept = loggers
                    .entry(path.clone())
                    .or_insert_with(|| CurveLogger::new(params))
                    .push(time, value, DataPoint::from(datapoint));
                if !kept.is_empty() {
                    yield Ok(SubscriptionEvent {
                        subscription_id: subscription_id.clone(),
                        data: Data::Series(DataSeries {
                            path: path.into(),
                            dp: kept,
                        }),
                        ts: now(),
                    });
                }
            }
        }

        // The broker stream ended: send what is still buffered. Unsubscribing
        // aborts the outgoing stream instead, so this does not run then.
        for (path, mut logger) in loggers {
            let kept = logger.flush();
            if !kept.is_empty() {
                yield Ok(SubscriptionEvent {
                    subscription_id: subscription_id.clone(),
                    data: Data::Series(DataSeries {
                        path: path.into(),
                        dp: kept,
                    }),
                    ts: now(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(maxerr: f64, bufsize: usize) -> CurvelogParams {
        valid(maxerr, bufsize as f64)
    }

    fn valid(maxerr: f64, bufsize: f64) -> CurvelogParams {
        CurvelogParams::new(maxerr, bufsize)
            .unwrap_or_else(|_| panic!("rejected {maxerr}, {bufsize}"))
    }

    /// Feeds `(time, value)` samples through a logger and returns what it sends.
    fn run(samples: &[(f64, f64)], p: CurvelogParams) -> Vec<(f64, f64)> {
        let mut logger = CurveLogger::new(p);
        let mut sent = Vec::new();
        for &(t, v) in samples {
            sent.extend(logger.push(t, v, (t, v)));
        }
        sent.extend(logger.flush());
        sent
    }

    /// Largest distance between a raw sample and the line through the sent samples.
    fn max_error(raw: &[(f64, f64)], sent: &[(f64, f64)]) -> f64 {
        let mut j = 0;
        raw.iter()
            .map(|&(t, v)| {
                while j + 2 < sent.len() && sent[j + 1].0 <= t {
                    j += 1;
                }
                let (a, b) = (sent[j], sent[(j + 1).min(sent.len() - 1)]);
                let predicted = if b.0 > a.0 {
                    a.1 + (b.1 - a.1) * (t - a.0) / (b.0 - a.0)
                } else {
                    a.1
                };
                (v - predicted).abs()
            })
            .fold(0.0, f64::max)
    }

    /// Loads `Vehicle.Speed` from an integration-test CSV (`field,signal,value,delay`).
    fn load_csv(text: &str) -> Vec<(f64, f64)> {
        let mut t = 0.0;
        let mut out = Vec::new();
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split(',').collect();
            if cols.len() < 4 || cols[0] != "current" || cols[1] != "Vehicle.Speed" {
                continue;
            }
            out.push((t, cols[2].parse().unwrap()));
            t += cols[3].parse::<f64>().unwrap_or(1.0);
        }
        out
    }

    /// Small deterministic pseudo-random generator, so the tests need no crates.
    fn lcg(seed: &mut u64) -> f64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*seed >> 11) as f64 / (1u64 << 53) as f64
    }

    #[test]
    fn rejects_bad_parameters() {
        assert!(CurvelogParams::new(-0.1, 10.0).is_err());
        assert!(CurvelogParams::new(f64::NAN, 10.0).is_err());
        assert!(CurvelogParams::new(f64::INFINITY, 10.0).is_err());
        assert!(CurvelogParams::new(1.0, 0.0).is_err());
        assert!(CurvelogParams::new(1.0, 2.5).is_err());
        assert_eq!(valid(1.0, 10_000.0).bufsize, MAX_BUFSIZE);
        assert_eq!(valid(0.0, 1.0).bufsize, 1);
    }

    #[test]
    fn first_sample_is_sent_immediately() {
        let mut logger = CurveLogger::new(params(1.0, 10));
        assert_eq!(logger.push(0.0, 42.0, 42.0), vec![42.0]);
        assert!(logger.push(1.0, 43.0, 43.0).is_empty());
    }

    #[test]
    fn straight_line_sends_only_buffer_ends() {
        let raw: Vec<_> = (0..101).map(|i| (i as f64, 2.0 * i as f64)).collect();
        let sent = run(&raw, params(0.5, 25));
        assert_eq!(
            sent,
            vec![
                (0.0, 0.0),
                (25.0, 50.0),
                (50.0, 100.0),
                (75.0, 150.0),
                (100.0, 200.0)
            ]
        );
    }

    #[test]
    fn spike_is_kept() {
        let mut raw: Vec<_> = (0..20).map(|i| (i as f64, 0.0)).collect();
        raw[7].1 = 50.0;
        let sent = run(&raw, params(0.5, 8));
        assert!(sent.contains(&(7.0, 50.0)), "{sent:?}");
        assert!(max_error(&raw, &sent) <= 0.5);
    }

    #[test]
    fn error_bound_holds_on_random_signals() {
        let mut seed = 7;
        for &bufsize in &[1, 2, 3, 10, 50, 240] {
            for &maxerr in &[0.0, 0.1, 1.0, 3.8, 10.0] {
                let mut v = 50.0;
                let mut t = 0.0;
                let raw: Vec<_> = (0..2000)
                    .map(|_| {
                        t += 0.01 + lcg(&mut seed);
                        v += (lcg(&mut seed) - 0.5) * 6.0;
                        (t, v)
                    })
                    .collect();
                let sent = run(&raw, params(maxerr, bufsize));
                let err = max_error(&raw, &sent);
                assert!(
                    err <= maxerr + 1e-9,
                    "bufsize={bufsize} maxerr={maxerr}: error {err}"
                );
                assert_eq!(sent.first(), raw.first());
                assert_eq!(sent.last(), raw.last());
                assert!(sent.windows(2).all(|w| w[0].0 < w[1].0), "out of order");
            }
        }
    }

    #[test]
    fn repeated_timestamps_do_not_break_the_bound() {
        let raw = vec![
            (0.0, 1.0),
            (1.0, 5.0),
            (1.0, 9.0),
            (1.0, 5.0),
            (2.0, 1.0),
            (3.0, 1.0),
        ];
        let sent = run(&raw, params(0.5, 4));
        assert!(sent.iter().all(|s| s.1.is_finite()));
        assert!(sent.contains(&(1.0, 9.0)), "{sent:?}");
    }

    #[test]
    fn recorded_1hz_trip_at_fmd_threshold() {
        let raw = load_csv(include_str!("testdata/vehicle_speed_1hz.csv"));
        let sent = run(&raw, params(3.8, 50));
        assert!(max_error(&raw, &sent) <= 3.8 + 1e-9);
        assert!(
            sent.len() * 4 < raw.len(),
            "kept {} of {}",
            sent.len(),
            raw.len()
        );
    }

    #[test]
    fn synthetic_50hz_drive_at_fmd_threshold() {
        // Accelerate, cruise and brake at 50 Hz with up to +-0.5 km/h of noise.
        let mut seed = 11;
        let raw: Vec<_> = (0..15_000)
            .map(|i| {
                let t = i as f64 * 0.02;
                let speed = match t {
                    t if t < 60.0 => t * 1.5,
                    t if t < 240.0 => 90.0,
                    t => (90.0 - (t - 240.0) * 1.5).max(0.0),
                };
                (t, speed + lcg(&mut seed) - 0.5)
            })
            .collect();
        let sent = run(&raw, params(3.8, 100));
        assert!(max_error(&raw, &sent) <= 3.8 + 1e-9);
        assert!(
            sent.len() * 50 < raw.len(),
            "kept {} of {}",
            sent.len(),
            raw.len()
        );
    }

    fn sample(time: f64, value: f64) -> Sample<()> {
        Sample {
            time,
            value,
            item: None,
        }
    }

    #[test]
    fn rdp_keeps_nothing_of_nothing() {
        assert!(rdp_keep::<()>(&[], 1.0).is_empty());
    }

    #[test]
    fn vertical_error_without_time_span_uses_nearer_end() {
        let (a, b) = (sample(1.0, 0.0), sample(1.0, 10.0));
        assert_eq!(vertical_error(&a, &b, &sample(1.0, 3.0)), 3.0);
        assert_eq!(vertical_error(&a, &b, &sample(1.0, 8.0)), 2.0);
    }

    #[test]
    fn numeric_values_are_converted() {
        assert_eq!(numeric(&DataValue::Int32(-3)), Some(-3.0));
        assert_eq!(numeric(&DataValue::Int64(-4)), Some(-4.0));
        assert_eq!(numeric(&DataValue::Uint32(5)), Some(5.0));
        assert_eq!(numeric(&DataValue::Uint64(6)), Some(6.0));
        assert_eq!(numeric(&DataValue::Float(1.5)), Some(1.5));
        assert_eq!(numeric(&DataValue::Double(2.5)), Some(2.5));
        assert_eq!(numeric(&DataValue::Double(f64::NAN)), None);
        assert_eq!(numeric(&DataValue::Float(f32::INFINITY)), None);
        assert_eq!(numeric(&DataValue::Bool(true)), None);
        assert_eq!(numeric(&DataValue::String("1".to_owned())), None);
    }

    #[test]
    fn seconds_has_millisecond_resolution_on_both_sides_of_the_epoch() {
        let ms = std::time::Duration::from_micros(1_500_700);
        assert_eq!(seconds(UNIX_EPOCH + ms), 1.5);
        assert_eq!(seconds(UNIX_EPOCH - ms), -1.5);
    }

    fn speed_update(ms: u64, value: f64) -> Option<broker::EntryUpdates> {
        Some(broker::EntryUpdates {
            updates: vec![broker::ChangeNotification {
                id: 1,
                update: broker::EntryUpdate {
                    path: Some("Vehicle.Speed".to_string()),
                    datapoint: Some(broker::Datapoint {
                        ts: UNIX_EPOCH + std::time::Duration::from_millis(ms),
                        source_ts: None,
                        value: DataValue::Double(value),
                    }),
                    ..Default::default()
                },
                fields: Default::default(),
            }],
        })
    }

    fn sent_values(event: Result<SubscriptionEvent, SubscriptionErrorEvent>) -> usize {
        match event {
            Ok(SubscriptionEvent {
                data: Data::Series(series),
                ..
            }) => series.dp.len(),
            Ok(_) => panic!("expected a dp array"),
            Err(_) => panic!("expected an event, got an error"),
        }
    }

    #[tokio::test]
    async fn buffered_samples_are_sent_when_the_broker_stream_ends() {
        let updates = (0..4).map(|i| speed_update(i * 1000, i as f64 * 10.0));
        let events: Vec<_> = apply_curvelog_filter(
            SubscriptionId::new(),
            futures::stream::iter(updates),
            params(0.5, 10),
        )
        .collect()
        .await;
        assert_eq!(events.len(), 2);
        let mut events = events.into_iter();
        assert_eq!(sent_values(events.next().unwrap()), 1);
        // A straight line: only its end point is left to send.
        assert_eq!(sent_values(events.next().unwrap()), 1);
    }

    #[tokio::test]
    async fn nothing_is_sent_after_the_subscription_is_aborted() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (handle, registration) = futures::stream::AbortHandle::new_pair();
        let stream = futures::stream::Abortable::new(
            apply_curvelog_filter(
                SubscriptionId::new(),
                tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
                params(0.5, 10),
            ),
            registration,
        );
        tokio::pin!(stream);
        for i in 0..4 {
            tx.send(speed_update(i * 1000, i as f64 * 10.0)).unwrap();
        }
        assert_eq!(sent_values(stream.next().await.unwrap()), 1);
        handle.abort();
        drop(tx);
        assert!(stream.next().await.is_none());
    }
}
