//! Vectors computed with Python `hmac`/`hashlib` from the Dart derivation (inputs below).

use super::*;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("test hex"))
        .collect()
}

fn home() -> Key {
    plex_home_secret(12345, "ABCdef-0123").expect("home secret")
}

#[test]
fn hkdf_matches_rfc5869_case_1() {
    let ikm = [0x0bu8; 22];
    let salt = unhex("000102030405060708090a0b0c");
    let info = unhex("f0f1f2f3f4f5f6f7f8f9");
    let okm = hkdf32(&ikm, &salt, &info).expect("hkdf");
    assert_eq!(
        hex(&okm),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf"
    );
}

#[test]
fn derives_plex_and_jellyfin_secrets() {
    assert_eq!(
        hex(&home()),
        "2d5fdba6ea45a3a89dbc9d67ba7191e4ab65e264377142e67817ec01f0e295b5"
    );
    let jf = jellyfin_secret("ABCD", "EF01").expect("jellyfin secret");
    assert_eq!(
        hex(&jf),
        "186e50b7acab9f4bde116e6ee85581a1f16f5c0f46301e18f9b6a72d871970fb"
    );
}

#[test]
fn derives_discovery_key_context_id_and_tag() {
    let disc = discovery_key(&home()).expect("discovery");
    assert_eq!(
        hex(&disc),
        "74361737bc2bcc2d581adfa036bdb9bde5df8c51a529d4d9c529f2ff15cc2f38"
    );
    assert_eq!(
        auth_context_id(&home()).expect("id"),
        "v1.7tRSmTAHiI874QzBxfvNQQ"
    );
    let tag = "d587ae2e0c5d16235f7eca42f68590bbaa3ccc2590789be7acd46fa47e46b63c";
    assert_eq!(discovery_tag(&disc, 5_000_000).expect("tag"), tag);
    let window_start = 5_000_000 * 300;
    assert!(matches_discovery_tag(tag, &disc, window_start));
    assert!(matches_discovery_tag(tag, &disc, window_start + 300));
    assert!(!matches_discovery_tag(tag, &disc, window_start + 600));
}

#[test]
fn beacon_hmac_sorts_ips() {
    let disc = discovery_key(&home()).expect("discovery");
    let ips = vec!["192.168.1.5".to_owned(), "10.0.0.2".to_owned()];
    let fields = BeaconFields {
        version: 1,
        home_hash: "tag",
        name: "TV",
        platform: "android",
        client_id: "host-1",
        port: 48632,
        ips: &ips,
    };
    assert_eq!(
        beacon_hmac(&disc, &fields).expect("hmac"),
        "430fbb099ff1b42d9c242bea58584963a7a53f4c1fb6639c1505a54c937d81e1"
    );
}

#[test]
fn auth_tag_and_session_key() {
    let hn = [1u8; 32];
    let cn = [2u8; 32];
    let t = Transcript {
        host_nonce: &hn,
        client_nonce: &cn,
        host_client_id: "host-1",
        user_uuid: "uuid-1",
        client_identifier: "y2",
        device_name: "Y2",
        platform: "linux",
    };
    assert_eq!(
        auth_tag(&home(), &t).expect("tag"),
        "447a724659635dc20b2e85762b7beeac1378d6ee7228d0ad7677cd343b105dc5"
    );
    assert_eq!(
        hex(&session_key(&home(), &hn, &cn).expect("key")),
        "570bfcf5511474fc0a5b8e2f9f45bb5061feff0f1514b1e5a7ce9e8d7e8714db"
    );
}

#[test]
fn gcm_matches_nist_case_14_and_round_trips() {
    // McGrew & Viega GCM test case 14: zero key, zero IV, one zero block.
    let key = [0u8; 32];
    let sealed = seal(&key, &[0u8; 12], &[0u8; 16]).expect("seal");
    assert_eq!(
        hex(&sealed),
        "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919"
    );
    let nonce = frame_nonce(DIRECTION_CLIENT, 7);
    assert_eq!(hex(&nonce), "000000020000000000000007");
    let msg = br#"{"t":4}"#;
    let frame = seal(&key, &nonce, msg).expect("seal");
    assert_eq!(open(&key, &nonce, &frame).expect("open"), msg);
    let other = frame_nonce(DIRECTION_HOST, 7);
    assert!(open(&key, &other, &frame).is_err());
    assert!(open(&key, &nonce, &frame[..10]).is_err());
}
