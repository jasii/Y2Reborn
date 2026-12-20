//! The product sleep state (`y2-platform sleep status`, the receipt's `product`, `status`'s
//! `power.sleep`): written by the platform, read by Reborn.
// SPDX-License-Identifier: MIT
use crate::lenient;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// What woke the player (a same-boot Power or RTC interrupt delta; both: `multiple`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeSource {
    Power,
    Rtc,
    Multiple,
    Unknown,
}

/// The product sleep state (`product.state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductState {
    Idle,
    Requested,
    Preparing,
    Refused,
    Sleeping,
    Restoring,
    Waking,
    Restored,
    RestoreFailed,
}

/// The product state a receipt keeps (`product`) and `sleep status` prints: proven only by the same
/// boot's kernel journal and Reborn's acknowledgement. Read leniently: a state no version writes is
/// none (the receipt then reads as idle); fields of other versions are kept.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Product {
    #[serde(deserialize_with = "lenient::or_none")]
    pub state: Option<ProductState>,
    #[serde(deserialize_with = "lenient::text")]
    pub reason: Option<String>,
    #[serde(deserialize_with = "lenient::text")]
    pub request_boot_id: Option<String>,
    #[serde(deserialize_with = "lenient::or_none")]
    pub same_boot: Option<bool>,
    #[serde(deserialize_with = "lenient::is_true")]
    pub kernel_completed: bool,
    #[serde(deserialize_with = "lenient::or_none")]
    pub wake_reason: Option<WakeSource>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient::text"
    )]
    pub schema: Option<String>,
    /// The boot that read it (`sleep status`).
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient::there"
    )]
    pub boot_id: Option<Option<String>>,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Product {
    /// The product of a receipt that holds no known state.
    pub fn idle() -> Product {
        Product {
            state: Some(ProductState::Idle),
            wake_reason: Some(WakeSource::Unknown),
            ..Product::default()
        }
    }

    pub fn state_is(&self, state: ProductState) -> bool {
        self.state == Some(state)
    }

    /// Set the state and its reason.
    pub fn set(&mut self, state: ProductState, reason: Option<String>) {
        self.state = Some(state);
        self.reason = reason;
    }
}

/// Why Reborn does not ask for sleep now. Reborn's own rule (`automatic_sleep_tick`) in order: the
/// first that holds names the reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwakeReason {
    /// The screen is lit.
    ScreenOn,
    /// Sound plays (or a stream buffers).
    Playing,
    /// A platform task, a start, a scan or a search is in flight.
    Busy,
    /// Paused with Bluetooth headphones connected: their play button can still continue.
    HeadsetPause,
    /// The platform refused sleep for the charger and the cable is still in.
    ChargerHold,
    /// Dark or untouched for less than the minute automatic sleep waits.
    RecentActivity,
    /// A refused sleep waits before the next try.
    RetryWait,
    /// Sleep was asked for; the platform has not answered or refused.
    Requested,
}

impl AwakeReason {
    /// The record's key (`energy.json` `awake_seconds`).
    pub fn as_str(self) -> &'static str {
        match self {
            AwakeReason::ScreenOn => "screen_on",
            AwakeReason::Playing => "playing",
            AwakeReason::Busy => "busy",
            AwakeReason::HeadsetPause => "headset_pause",
            AwakeReason::ChargerHold => "charger_hold",
            AwakeReason::RecentActivity => "recent_activity",
            AwakeReason::RetryWait => "retry_wait",
            AwakeReason::Requested => "requested",
        }
    }
}

/// `/run/y2/awake.json`, where Reborn says why it keeps the player awake (power plan 2026-12, phase
/// 1a): written by Reborn when the reason changes, read by the platform's energy accounting each
/// second. Read leniently: a reason no version writes is none.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Awake {
    #[serde(deserialize_with = "lenient::or_none")]
    pub reason: Option<AwakeReason>,
    /// The audio output Reborn plays to (`wired`, `speaker`, `bluetooth`), if any.
    #[serde(deserialize_with = "lenient::text")]
    pub output: Option<String>,
}

/// Read-only subset of the power daemon's energy.json. Other counters remain private.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct EnergySummary {
    pub seconds: std::collections::BTreeMap<String, f64>,
    pub awake_seconds: std::collections::BTreeMap<String, f64>,
    pub sleep_runs: Vec<SleepRunSummary>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SleepRunSummary {
    pub asleep_seconds: f64,
    pub awake_seconds: f64,
    pub measured_seconds: f64,
    pub ma: f64,
}
