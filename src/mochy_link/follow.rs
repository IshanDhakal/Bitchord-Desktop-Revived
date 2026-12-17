//! The settings that follow a controller onto whatever it steers, in the words
//! the phone uses for them, so either side can win on the other. Only the ones
//! this app has follow; the phone's own extras are let go.

use serde_json::{json, Map, Value};

/// The link-followable settings, a snapshot of what this app's settings say.
#[derive(Clone, Debug, PartialEq)]
pub struct FollowSettings {
    pub normalize: bool,
    pub skip_silence: bool,
    pub autoplay: bool,
    /// High quality streams when on, data saver's low ones when off.
    pub high_quality: bool,
    pub hide_explicit: bool,
}

impl Default for FollowSettings {
    fn default() -> Self {
        Self { normalize: true, skip_silence: false, autoplay: true, high_quality: true, hide_explicit: false }
    }
}

impl FollowSettings {
    /// The same set the phone's `/settings` answers with, in the words the
    /// phone uses for them.
    pub fn list(&self) -> Value {
        json!([
            { "key": "normalize", "section": "Playback", "title": "Even out loudness", "type": "switch", "value": self.normalize },
            { "key": "skipSilence", "section": "Playback", "title": "Skip silence", "type": "switch", "value": self.skip_silence },
            { "key": "autoplay", "section": "Playback", "title": "Autoplay", "type": "switch", "value": self.autoplay },
            { "key": "audioQuality", "section": "YouTube", "title": "Audio quality", "type": "choice",
              "value": if self.high_quality { "HIGH" } else { "LOW" },
              "options": [{ "value": "HIGH", "label": "High" }, { "value": "LOW", "label": "Data saver" }] },
            { "key": "hideExplicit", "section": "General", "title": "Hide explicit songs", "type": "switch", "value": self.hide_explicit },
        ])
    }
}

/// What this app's settings say, for each one a phone has too.
pub fn values(s: &FollowSettings) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("normalize".into(), json!(s.normalize));
    out.insert("skipSilence".into(), json!(s.skip_silence));
    out.insert("autoplay".into(), json!(s.autoplay));
    out.insert("audioQuality".into(), json!(if s.high_quality { "HIGH" } else { "LOW" }));
    out.insert("hideExplicit".into(), json!(s.hide_explicit));
    out
}

/// A controller's values land here, keys this app doesn't have are let go, and
/// true when anything really changed.
pub fn apply(s: &mut FollowSettings, incoming: &Map<String, Value>) -> bool {
    let before = values(s);
    for (key, value) in incoming {
        apply_one(s, key, value);
    }
    values(s) != before
}

/// False when the key isn't one that follows, so an older single-key call can
/// still try the rest.
pub fn apply_one(s: &mut FollowSettings, key: &str, value: &Value) -> bool {
    let on = value.as_bool();
    let word = value.as_str();
    match (key, on, word) {
        ("normalize", Some(v), _) => s.normalize = v,
        ("skipSilence", Some(v), _) => s.skip_silence = v,
        ("autoplay", Some(v), _) => s.autoplay = v,
        ("hideExplicit", Some(v), _) => s.hide_explicit = v,
        // Medium sits between this app's two, and Auto picks between them by itself.
        ("audioQuality", _, Some(v)) => s.high_quality = v != "LOW",
        _ => return false,
    }
    true
}

/// Only what differs from what the other side already took.
pub fn changed(now: &Map<String, Value>, landed: &Map<String, Value>) -> Map<String, Value> {
    now.iter().filter(|(key, value)| landed.get(*key) != Some(*value)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_back_the_same_after_a_round_trip() {
        let mut here = FollowSettings::default();
        here.skip_silence = true;
        here.high_quality = false;
        let sent = values(&here);
        let mut there = FollowSettings::default();
        assert!(apply(&mut there, &sent));
        assert_eq!(values(&there), sent);
        assert!(!apply(&mut there, &sent));
    }

    #[test]
    fn a_phone_only_mode_lands_on_the_closest_one_here() {
        let mut s = FollowSettings::default();
        let mut sent = Map::new();
        sent.insert("transition".into(), json!("CROSSMIX"));
        sent.insert("audioQuality".into(), json!("MEDIUM"));
        sent.insert("playerStyle".into(), json!("FLAGSHIP"));
        apply(&mut s, &sent);
        assert_eq!(values(&s)["audioQuality"], json!("HIGH"));
    }
}
