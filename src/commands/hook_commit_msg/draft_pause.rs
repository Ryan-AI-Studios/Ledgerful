//! Stop asking a local model that keeps missing the draft budget (0717).
//!
//! Each miss costs the commit the whole budget and brings nothing. The first
//! miss is often only a model that is still loading, so two are needed.

use crate::commands::hook_sidecar::hash_message;
use crate::config::model::LocalModelConfig;
use crate::local_model::client::DraftSkip;
use chrono::{DateTime, Duration, Utc};
use std::fs;

const TIMEOUTS_BEFORE_PAUSE: u32 = 2;
const PAUSE_HOURS: i64 = 24;

#[derive(serde::Serialize, serde::Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftPause {
    /// Hash of the model settings, so that another model is asked at once.
    model: String,
    timeouts: u32,
    /// Unix seconds.
    paused_until: i64,
}

impl DraftPause {
    /// The saved state, or a new one when there is none for this model.
    pub(super) fn load(path: &camino::Utf8Path, config: &LocalModelConfig) -> Self {
        let model = model_key(config);
        fs::read_to_string(path.as_std_path())
            .ok()
            .and_then(|data| serde_json::from_str::<Self>(&data).ok())
            .filter(|saved| saved.model == model)
            .unwrap_or(Self {
                model,
                ..Self::default()
            })
    }

    /// Best effort: without the file the model is simply asked again.
    pub(super) fn save(&self, path: &camino::Utf8Path) {
        if let Ok(data) = serde_json::to_string(self) {
            let _ = fs::write(path.as_std_path(), data);
        }
    }

    /// End of the pause, when one is running at `now`.
    pub(super) fn paused_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let until = DateTime::from_timestamp(self.paused_until, 0)?;
        // A later end than a pause can have means that the clock was wrong.
        (now < until && until <= now + Duration::hours(PAUSE_HOURS)).then_some(until)
    }

    /// Take in the result of an attempt. A pause starts the count again, so
    /// that a model which is only slow to load gets a second try after it.
    pub(super) fn record<T>(&mut self, result: &Result<T, DraftSkip>, now: DateTime<Utc>) {
        match result {
            Ok(_) => {
                self.timeouts = 0;
                self.paused_until = 0;
            }
            Err(DraftSkip::TimedOut) => {
                self.timeouts = self.timeouts.saturating_add(1);
                if self.timeouts >= TIMEOUTS_BEFORE_PAUSE {
                    self.timeouts = 0;
                    self.paused_until = (now + Duration::hours(PAUSE_HOURS)).timestamp();
                }
            }
            Err(_) => {}
        }
    }
}

fn model_key(config: &LocalModelConfig) -> String {
    hash_message(&format!(
        "{}\n{}\n{}",
        config.generation_url.as_deref().unwrap_or_default(),
        config.base_url,
        config.generation_model
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hours: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).expect("timestamp") + Duration::hours(hours)
    }

    fn timed_out() -> Result<(), DraftSkip> {
        Err(DraftSkip::TimedOut)
    }

    #[test]
    fn two_timeouts_pause_for_a_day() {
        let mut state = DraftPause::default();
        state.record(&timed_out(), at(0));
        assert_eq!(state.paused_until(at(0)), None);
        state.record(&timed_out(), at(1));
        assert_eq!(state.paused_until(at(1)), Some(at(25)));
        assert_eq!(state.paused_until(at(24)), Some(at(25)));
        assert_eq!(state.paused_until(at(25)), None);
        // Asked twice again after the pause.
        state.record(&timed_out(), at(26));
        assert_eq!(state.paused_until(at(26)), None);
        state.record(&timed_out(), at(27));
        assert_eq!(state.paused_until(at(27)), Some(at(51)));
    }

    #[test]
    fn a_draft_clears_the_count_and_other_failures_do_not() {
        let mut state = DraftPause::default();
        state.record(&timed_out(), at(0));
        state.record::<()>(&Err(DraftSkip::ModelError("refused".to_string())), at(0));
        state.record(&timed_out(), at(0));
        assert!(state.paused_until(at(0)).is_some());

        state.record(&Ok(()), at(30));
        assert_eq!(state.paused_until(at(1)), None);
        state.record(&timed_out(), at(31));
        assert_eq!(state.paused_until(at(31)), None);
    }

    #[test]
    fn a_clock_that_was_ahead_does_not_pause_for_longer() {
        let mut state = DraftPause::default();
        state.record(&timed_out(), at(1000));
        state.record(&timed_out(), at(1000));
        assert_eq!(state.paused_until(at(0)), None);
    }

    #[test]
    fn the_state_belongs_to_one_model_and_a_broken_file_is_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path =
            camino::Utf8PathBuf::from_path_buf(dir.path().join("draft_pause.json")).expect("utf-8");
        let mut config = LocalModelConfig {
            base_url: "http://127.0.0.1:1".to_string(),
            ..Default::default()
        };
        let mut state = DraftPause::load(&path, &config);
        state.record(&timed_out(), at(0));
        state.record(&timed_out(), at(0));
        state.save(&path);
        assert_eq!(DraftPause::load(&path, &config), state);

        config.generation_model = "another".to_string();
        assert_eq!(
            DraftPause::load(&path, &config).paused_until(at(0)),
            None,
            "another model is asked at once"
        );

        fs::write(&path, "{").expect("write");
        assert_eq!(DraftPause::load(&path, &config).timeouts, 0);
    }
}
