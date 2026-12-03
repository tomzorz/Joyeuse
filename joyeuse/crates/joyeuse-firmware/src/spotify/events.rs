//! Soloist's event stream, turned into Joyeuse's Spotify playback state.
//!
//! `soloist ctl trace` prints every event of Soloist's WebSocket API as one
//! line, `<unix ms> <json object>`, after a `connected to ws://…` banner. The
//! first events after connecting are a full `auth_state` and `playback_state`;
//! later ones (`track_changed`, `volume_changed`, `position_sync`, …) carry
//! only part of those fields. So every event is applied field by field:
//! whatever it carries updates the state, and nothing depends on its type.

use joyeuse_common::protocol::TrackInfo;
use serde_json::Value;

/// Playback as Soloist last reported it.
#[derive(Debug, Clone, Default)]
pub struct Playback {
    /// Whether an account is signed in on the device; `None` before Soloist said.
    pub logged_in: Option<bool>,
    pub playing: bool,
    pub shuffle: bool,
    pub repeat_context: bool,
    pub repeat_track: bool,
    /// Soloist's volume, 0 to 100; `None` before Soloist said.
    pub volume: Option<u8>,
    pub position_ms: u32,
    pub track: Option<TrackInfo>,
}

/// What one event changed that the subsystem acts on beyond rebroadcasting.
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    pub playing: Option<bool>,
    pub volume: Option<u8>,
    pub logged_in: Option<bool>,
    /// A different track (or none) is loaded.
    pub track: bool,
    /// The event touched any field at all.
    pub any: bool,
}

/// The JSON object of one trace line; `None` for the banner and anything else
/// that is not an event.
pub fn parse_line(line: &str) -> Option<Value> {
    let line = line.trim();
    let json = match line.split_once(' ') {
        Some((stamp, rest)) if stamp.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => line,
    };
    if !json.starts_with('{') {
        return None;
    }
    serde_json::from_str(json).ok()
}

impl Playback {
    /// Apply one event.
    pub fn apply(&mut self, event: &Value) -> Changes {
        let mut c = Changes::default();

        if let Some(logged_in) = event.get("logged_in").and_then(Value::as_bool) {
            if self.logged_in != Some(logged_in) {
                c.logged_in = Some(logged_in);
            }
            self.logged_in = Some(logged_in);
            c.any = true;
        }

        if let Some(status) = event.get("status").and_then(Value::as_str) {
            let playing = status == "playing";
            if playing != self.playing {
                c.playing = Some(playing);
            }
            self.playing = playing;
            if status == "stopped" {
                c.track |= self.track.take().is_some();
                self.position_ms = 0;
            }
            c.any = true;
        }

        if let Some(item) = event.get("item") {
            match track_info(item) {
                Some(track) => {
                    c.track |=
                        self.track.as_ref().map(|t| t.uri.as_str()) != Some(track.uri.as_str());
                    self.track = Some(track);
                }
                None => c.track |= self.track.take().is_some(),
            }
            c.any = true;
        }

        let position = event
            .pointer("/position/position_ms")
            .or_else(|| event.get("position_ms"))
            .and_then(Value::as_u64);
        if let Some(ms) = position {
            self.position_ms = ms.min(u32::MAX as u64) as u32;
            if let Some(track) = self.track.as_mut() {
                track.position_ms = self.position_ms;
            }
            c.any = true;
        }

        if let Some(volume) = event.get("volume").and_then(Value::as_u64) {
            let volume = volume.min(100) as u8;
            if self.volume != Some(volume) {
                c.volume = Some(volume);
            }
            self.volume = Some(volume);
            c.any = true;
        }

        if let Some(options) = event.get("options") {
            if let Some(shuffle) = options.get("shuffle").and_then(Value::as_bool) {
                self.shuffle = shuffle;
                c.any = true;
            }
            if let Some(repeat) = options.get("repeat").and_then(Value::as_str) {
                self.repeat_context = repeat == "context";
                self.repeat_track = repeat == "track";
                c.any = true;
            }
        }
        c
    }
}

/// A playback item (`item` of `playback_state`) as Joyeuse's TrackInfo.
fn track_info(item: &Value) -> Option<TrackInfo> {
    let uri = item.get("uri")?.as_str()?.to_string();
    let text = |pointer: &str| {
        item.pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let artist = item
        .pointer("/decorations/creators")
        .and_then(Value::as_array)
        .map(|creators| {
            creators
                .iter()
                .filter_map(|c| {
                    c.pointer("/entity/decorations/identity/name")
                        .and_then(Value::as_str)
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    // The dashboard shows the cover at about 300 px, Spotify's "default" size.
    let covers = item
        .pointer("/decorations/visual_identity/cover")
        .and_then(Value::as_array);
    let cover_url = covers
        .and_then(|covers| {
            covers
                .iter()
                .find(|c| c.get("size").and_then(Value::as_str) == Some("default"))
                .or_else(|| covers.first())
        })
        .and_then(|c| c.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let duration_ms = item
        .pointer("/decorations/playback/duration_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(u32::MAX as u64) as u32;
    let is_explicit = item
        .pointer("/decorations/playback/content_ratings")
        .and_then(Value::as_array)
        .is_some_and(|ratings| {
            ratings
                .iter()
                .any(|r| r.to_string().to_ascii_lowercase().contains("explicit"))
        });
    Some(TrackInfo {
        title: text("/decorations/identity/name"),
        artist,
        album: text("/decorations/parent/entity/decorations/identity/name"),
        duration_ms,
        position_ms: 0,
        cover_url,
        uri,
        is_explicit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shape of Soloist 1.4.0.24's trace, as captured on an Invoke; the
    // titles and URIs are made up.
    const AUTH: &str = r#"1796031236082 {"type":"auth_state","logged_in":true,"is_active":false,"device_name":"Living Room"}"#;
    const PLAYBACK: &str = r#"1796031236082 {"type":"playback_state","status":"playing","item":{"uri":"spotify:track:0000000000000000000001","entity_type":"track","decorations":{"identity":{"name":"First Song"},"visual_identity":{"cover":[{"url":"https://i.scdn.co/image/small","size":"small"},{"url":"https://i.scdn.co/image/default","size":"default"},{"url":"https://i.scdn.co/image/large","size":"large"}]},"parent":{"entity":{"uri":"spotify:album:0000000000000000000002","entity_type":"album","decorations":{"identity":{"name":"An Album"}}}},"creators":[{"entity":{"uri":"spotify:artist:0000000000000000000003","entity_type":"artist","decorations":{"identity":{"name":"One Artist"}}}},{"entity":{"uri":"spotify:artist:0000000000000000000004","entity_type":"artist","decorations":{"identity":{"name":"Another"}}}}],"playback":{"duration_ms":143541,"content_ratings":[]}}},"context":{"uri":"spotify:playlist:0000000000000000000005","entity_type":"playlist","decorations":{"identity":{"name":"A Playlist"}}},"position":{"position_ms":13787,"timestamp_ms":1796031221545,"speed":1},"volume":97,"is_active":false,"options":{"shuffle":false,"repeat":"context","playback_speed":1}}"#;

    fn apply(pb: &mut Playback, line: &str) -> Changes {
        pb.apply(&parse_line(line).expect("an event"))
    }

    #[test]
    fn banner_and_noise_are_not_events() {
        assert!(parse_line("connected to ws://127.0.0.1:8099").is_none());
        assert!(parse_line("").is_none());
        assert!(parse_line("1796031236082 not json").is_none());
    }

    #[test]
    fn auth_state_sets_login() {
        let mut pb = Playback::default();
        let c = apply(&mut pb, AUTH);
        assert_eq!(c.logged_in, Some(true));
        assert_eq!(pb.logged_in, Some(true));
        // The same state again is no change.
        assert_eq!(apply(&mut pb, AUTH).logged_in, None);
    }

    #[test]
    fn playback_state_fills_everything() {
        let mut pb = Playback::default();
        let c = apply(&mut pb, PLAYBACK);
        assert_eq!(c.playing, Some(true));
        assert_eq!(c.volume, Some(97));
        assert!(c.track);
        assert!(pb.playing);
        assert!(!pb.shuffle);
        assert!(pb.repeat_context);
        assert!(!pb.repeat_track);
        assert_eq!(pb.position_ms, 13787);
        let t = pb.track.as_ref().unwrap();
        assert_eq!(t.title, "First Song");
        assert_eq!(t.artist, "One Artist, Another");
        assert_eq!(t.album, "An Album");
        assert_eq!(t.duration_ms, 143541);
        assert_eq!(t.position_ms, 13787);
        assert_eq!(t.cover_url, "https://i.scdn.co/image/default");
        assert_eq!(t.uri, "spotify:track:0000000000000000000001");
        assert!(!t.is_explicit);
        // Repeating it changes nothing the subsystem acts on.
        let again = apply(&mut pb, PLAYBACK);
        assert_eq!(
            (again.playing, again.volume, again.track),
            (None, None, false)
        );
    }

    #[test]
    fn partial_events_update_only_their_fields() {
        let mut pb = Playback::default();
        apply(&mut pb, PLAYBACK);
        let c = apply(
            &mut pb,
            r#"1796031240000 {"type":"volume_changed","volume":40}"#,
        );
        assert_eq!(c.volume, Some(40));
        assert!(pb.playing);
        assert!(pb.track.is_some());

        let c = apply(
            &mut pb,
            r#"1796031241000 {"type":"playback_state","status":"paused"}"#,
        );
        assert_eq!(c.playing, Some(false));
        assert!(pb.track.is_some());

        apply(
            &mut pb,
            r#"1796031242000 {"type":"position_sync","position":{"position_ms":60000}}"#,
        );
        assert_eq!(pb.position_ms, 60000);
        assert_eq!(pb.track.as_ref().unwrap().position_ms, 60000);

        apply(
            &mut pb,
            r#"1796031243000 {"type":"playback_state","options":{"shuffle":true,"repeat":"track"}}"#,
        );
        assert!(pb.shuffle);
        assert!(!pb.repeat_context);
        assert!(pb.repeat_track);
    }

    #[test]
    fn stopped_or_empty_item_clears_the_track() {
        let mut pb = Playback::default();
        apply(&mut pb, PLAYBACK);
        let c = apply(&mut pb, r#"1 {"type":"playback_state","status":"stopped"}"#);
        assert!(c.track);
        assert!(pb.track.is_none());
        assert_eq!(pb.position_ms, 0);

        apply(&mut pb, PLAYBACK);
        let c = apply(&mut pb, r#"2 {"type":"track_changed","item":null}"#);
        assert!(c.track);
        assert!(pb.track.is_none());
    }

    #[test]
    fn explicit_rating_is_read() {
        let mut pb = Playback::default();
        apply(
            &mut pb,
            r#"1 {"item":{"uri":"spotify:track:x","decorations":{"identity":{"name":"T"},"playback":{"duration_ms":1000,"content_ratings":["EXPLICIT"]}}}}"#,
        );
        assert!(pb.track.unwrap().is_explicit);
    }
}
