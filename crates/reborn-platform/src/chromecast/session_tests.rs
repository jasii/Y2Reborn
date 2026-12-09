use super::messages::{self as msg, Media};
use super::proto::{take_frame, CastMessage, DecodeError, Payload, MAX_MESSAGE};

fn sample() -> CastMessage {
    CastMessage::text(
        "sender-0",
        "receiver-0",
        msg::NS_RECEIVER,
        r#"{"type":"GET_STATUS","requestId":1}"#.into(),
    )
}

#[test]
fn a_message_round_trips_through_protobuf() {
    let message = sample();
    assert_eq!(CastMessage::decode(&message.encode()), Ok(message));
    let binary = CastMessage {
        payload: Payload::Binary(vec![0, 1, 2, 255]),
        ..sample()
    };
    assert_eq!(CastMessage::decode(&binary.encode()), Ok(binary));
}

#[test]
fn the_encoding_is_the_protobuf_of_the_cast_message() {
    let message = CastMessage::text("a", "b", "n", "{}".into());
    // version 0, source, destination, namespace, payload type 0, text.
    let expected = [
        0x08, 0x00, 0x12, 1, b'a', 0x1a, 1, b'b', 0x22, 1, b'n', 0x28, 0x00, 0x32, 2, b'{', b'}',
    ];
    assert_eq!(message.encode(), expected);
    let frame = message.frame();
    assert_eq!(&frame[..4], &(expected.len() as u32).to_be_bytes());
    assert_eq!(&frame[4..], &expected);
}

#[test]
fn a_long_payload_uses_a_multi_byte_length() {
    let long = "x".repeat(70_000);
    let message = CastMessage::text("sender-0", "receiver-0", msg::NS_MEDIA, long);
    assert_eq!(CastMessage::decode(&message.encode()), Ok(message));
}

#[test]
fn unknown_fields_are_skipped() {
    let mut bytes = sample().encode();
    // field 9 varint, field 10 length-delimited, field 11 fixed32, field 12 fixed64.
    bytes.extend_from_slice(&[0x48, 0x96, 0x01, 0x52, 2, 7, 7, 0x5d, 1, 2, 3, 4]);
    bytes.extend_from_slice(&[0x61, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(CastMessage::decode(&bytes), Ok(sample()));
}

#[test]
fn damaged_messages_are_refused() {
    let bytes = sample().encode();
    for cut in [1, 3, 10, bytes.len() - 1] {
        assert_eq!(
            CastMessage::decode(&bytes[..cut]),
            Err(DecodeError::Truncated),
            "cut at {cut}"
        );
    }
    assert_eq!(CastMessage::decode(&[0x0b]), Err(DecodeError::BadWireType));
    assert_eq!(
        CastMessage::decode(&[0x08, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80]),
        Err(DecodeError::BadVarint)
    );
    // Text that is not UTF-8.
    assert_eq!(
        CastMessage::decode(&[0x12, 1, 0xff]),
        Err(DecodeError::BadText)
    );
    // Valid but with no source: refused.
    assert_eq!(
        CastMessage::decode(&[0x08, 0x00]),
        Err(DecodeError::MissingField)
    );
    // A length that points past the end.
    assert_eq!(
        CastMessage::decode(&[0x12, 0xff, 0xff, 0xff, 0xff, 0x0f, 1]),
        Err(DecodeError::Truncated)
    );
}

#[test]
fn frames_come_out_whole_and_in_order() {
    let first = sample();
    let second = CastMessage::text("a", "b", "c", "d".into());
    let mut buffer = first.frame();
    let both = [first.frame(), second.frame()].concat();
    // Half a frame is not a message yet.
    buffer.truncate(buffer.len() - 3);
    assert_eq!(take_frame(&mut buffer), Ok(None));
    let mut buffer = both[..both.len() - 2].to_vec();
    assert_eq!(take_frame(&mut buffer), Ok(Some(first)));
    assert_eq!(take_frame(&mut buffer), Ok(None));
    buffer.extend_from_slice(&both[both.len() - 2..]);
    assert_eq!(take_frame(&mut buffer), Ok(Some(second)));
    assert!(buffer.is_empty());
    let mut tiny = vec![0, 0];
    assert_eq!(take_frame(&mut tiny), Ok(None));
}

#[test]
fn a_frame_larger_than_the_limit_is_refused() {
    let mut buffer = ((MAX_MESSAGE + 1) as u32).to_be_bytes().to_vec();
    assert_eq!(take_frame(&mut buffer), Err(DecodeError::TooLarge));
}

fn song() -> Media {
    Media {
        url: "http://10.0.0.2:80/t/1.flac".into(),
        content_type: "audio/flac".into(),
        live: false,
        title: "Night Drive".into(),
        artist: "Luca".into(),
        album: "Roads".into(),
        album_artist: "Luca".into(),
        track_number: 3,
        disc_number: 0,
        duration_ms: 200_500,
        images: vec!["http://10.0.0.2:80/c.jpg".into()],
    }
}

#[test]
fn a_song_carries_music_track_metadata_with_images() {
    let json = song().json();
    assert_eq!(
        json.get("contentId"),
        Some(&"http://10.0.0.2:80/t/1.flac".into())
    );
    assert_eq!(json.get("streamType"), Some(&"BUFFERED".into()));
    assert_eq!(json.get("duration"), Some(&serde_json::json!(200.5)));
    let metadata = json.get("metadata").cloned().unwrap_or_default();
    assert_eq!(metadata.get("metadataType"), Some(&serde_json::json!(3)));
    assert_eq!(metadata.get("albumName"), Some(&"Roads".into()));
    assert_eq!(metadata.get("trackNumber"), Some(&serde_json::json!(3)));
    assert_eq!(metadata.get("discNumber"), None);
    assert_eq!(
        metadata.get("images"),
        Some(&serde_json::json!([{"url": "http://10.0.0.2:80/c.jpg"}]))
    );
}

#[test]
fn a_station_is_a_live_stream_without_a_duration() {
    let station = Media {
        live: true,
        images: Vec::new(),
        ..song()
    };
    let json = station.json();
    assert_eq!(json.get("streamType"), Some(&"LIVE".into()));
    assert_eq!(json.get("duration"), None);
    assert_eq!(json.get("metadata").and_then(|m| m.get("images")), None);
}

#[test]
fn receiver_replies_are_read_tolerantly() {
    let status = msg::receiver_status(
        r#"{"type":"RECEIVER_STATUS","requestId":3,"status":{"applications":[
        {"appId":"CC1AD845","transportId":"web-9","sessionId":"s","extra":[1]}],
        "volume":{"level":0.25,"muted":false}}}"#,
    );
    assert_eq!(status.applications.len(), 1);
    assert_eq!(status.applications[0].transport_id, "web-9");
    assert_eq!(status.volume.and_then(|v| v.level), Some(0.25));
    assert!(msg::receiver_status("not json").applications.is_empty());
    assert!(msg::receiver_status(r#"{"status":"nope"}"#)
        .applications
        .is_empty());
    let media = msg::media_statuses(
        r#"{"type":"MEDIA_STATUS","status":[{"mediaSessionId":4,"playerState":"PLAYING",
        "currentTime":12.5,"currentItemId":2,"media":{"contentId":"u"}}]}"#,
    );
    assert_eq!(media.len(), 1);
    assert_eq!(media[0].media_session_id, 4);
    assert_eq!(media[0].current_item_id, Some(2));
    assert!(msg::media_statuses(r#"{"status":[]}"#).is_empty());
    assert_eq!(msg::header(r#"{"type":"PONG"}"#).kind, "PONG");
    assert_eq!(msg::header("{").kind, "");
}

#[test]
fn volume_is_kept_between_zero_and_one() {
    let text = msg::set_volume(1, 1.7);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    assert_eq!(
        value.get("volume").and_then(|v| v.get("level")),
        Some(&serde_json::json!(1.0))
    );
}

#[test]
fn a_photo_loads_as_photo_metadata_without_a_stream() {
    let media = crate::chromecast::messages::Media {
        url: "http://10.0.0.2:4000/photo-1.jpg".into(),
        content_type: "image/jpeg".into(),
        title: "IMG_1.JPG".into(),
        duration_ms: 0,
        ..Default::default()
    };
    let json = media.json();
    assert_eq!(json["streamType"], serde_json::json!("NONE"));
    assert_eq!(json["metadata"]["metadataType"], serde_json::json!(4));
    assert!(json.get("duration").is_none());
}

#[test]
fn a_playback_rate_names_the_media_session() {
    let text = msg::set_playback_rate(7, 3, 1.5);
    let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    assert_eq!(value["type"], "SET_PLAYBACK_RATE");
    assert_eq!(value["mediaSessionId"], 3);
    assert_eq!(value["playbackRate"], 1.5);
}
