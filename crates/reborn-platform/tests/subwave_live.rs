//! Talks to a real SubWave station, read-only (state, lyrics, like status; never a like or a
//! request). Ignored by default; run with
//! `SUBWAVE_URL=https://radio.example.com SUBWAVE_PASS=p \
//!  cargo test -p reborn-platform --test subwave_live -- --ignored --nocapture`.

use reborn_platform::subwave::api::Client;
use reborn_platform::subwave::{now_playing, OnAir, Saved};

#[test]
#[ignore = "needs a SubWave station (SUBWAVE_URL, SUBWAVE_PASS)"]
fn read_state_lyrics_and_like_status() {
    let (Ok(url), Ok(password)) = (std::env::var("SUBWAVE_URL"), std::env::var("SUBWAVE_PASS"))
    else {
        eprintln!("SUBWAVE_URL / SUBWAVE_PASS not set; skipping");
        return;
    };
    let station = Saved {
        url: url.trim_end_matches('/').to_string(),
        password,
        name: "live".to_string(),
        ..Saved::default()
    };
    let client = Client::new(&station);

    let state = client.state().expect("state parses");
    println!(
        "state: private_player={} listener_auth={} lyrics={} requests_open={}",
        state.privacy.private_player,
        state.privacy.listener_auth,
        state.lyrics.enabled,
        state.requests_open()
    );

    let like = client.like_status().expect("like status parses");
    println!(
        "like: enabled={} liked={} count={}",
        like.enabled, like.liked, like.count
    );

    let song_id = match now_playing(&station).expect("feed parses") {
        Some(OnAir::Song {
            title,
            artist,
            song_id,
            ..
        }) => {
            println!(
                "now playing: {title} / {artist}, song id present: {}",
                song_id.is_some()
            );
            song_id
        }
        other => {
            println!(
                "now playing: no song ({})",
                if other.is_some() { "segment" } else { "none" }
            );
            None
        }
    };

    let lyrics = client.lyrics(song_id.as_deref()).expect("lyrics parse");
    println!(
        "lyrics: synced={} lines={} pending={} source={:?}",
        lyrics.synced,
        lyrics.lines.len(),
        lyrics.pending,
        lyrics.source
    );
}
