//! Secrets inside web addresses: the password a station address carries in its query
//! (`?auth=...`) or in front of the host (`user:pass@host`). Everything that shows or records a
//! station address (names, Track Info, logs, error reports, the session) goes through here.

/// The text that stands where a secret was.
pub const MASK: &str = "[redacted]";

/// Query keys whose values are secrets.
const SECRET_KEYS: [&str; 8] = [
    "auth",
    "password",
    "pass",
    "token",
    "api_key",
    "apikey",
    "x-plex-token",
    "x-emby-token",
];

/// `text` with the user information of every web address (`user:pass@`) and the value of every
/// secret query key (`auth=`) replaced by [`MASK`]. Text without either comes back unchanged.
pub fn url_secrets(text: &str) -> String {
    query_secrets(&userinfo(text))
}

/// The host (and port) of an address, without any user information.
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.rsplit('@').next().unwrap_or(authority)
}

fn ends_token(c: char) -> bool {
    c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>')
}

/// `scheme://user:pass@host` becomes `scheme://[redacted]@host`.
fn userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let start = at + 3;
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let authority_end = rest
            .find(|c: char| ends_token(c) || matches!(c, '/' | '?' | '#'))
            .unwrap_or(rest.len());
        if let Some(sign) = rest[..authority_end].rfind('@') {
            out.push_str(MASK);
            out.push('@');
            rest = &rest[sign + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// `...?auth=SECRET&x=1` becomes `...?auth=[redacted]&x=1`.
fn query_secrets(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut before = ' ';
    while i < text.len() {
        let key = (!before.is_alphanumeric() && before != '_')
            .then(|| {
                SECRET_KEYS.iter().find(|key| {
                    lower[i..].starts_with(**key) && lower[i + key.len()..].starts_with('=')
                })
            })
            .flatten();
        if let Some(key) = key {
            let value = i + key.len() + 1;
            out.push_str(&text[i..value]);
            out.push_str(MASK);
            let length = text[value..]
                .find(|c: char| ends_token(c) || c == '&' || c == '#')
                .unwrap_or(text.len() - value);
            i = value + length;
            before = '=';
            continue;
        }
        let Some(c) = text[i..].chars().next() else {
            break;
        };
        out.push(c);
        before = c;
        i += c.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_password_and_the_user_information_are_masked() {
        assert_eq!(
            url_secrets("https://radio.example/stream.mp3?auth=s3cret"),
            "https://radio.example/stream.mp3?auth=[redacted]"
        );
        assert_eq!(
            url_secrets("http://luca:s3cret@radio.example:8000/live?x=1&auth=p%40ss&y=2#a"),
            "http://[redacted]@radio.example:8000/live?x=1&auth=[redacted]&y=2#a"
        );
        let logged = "Failed: GET http://u:p@h/x?AUTH=abc then 'https://h/y?token=zz'";
        let masked = "Failed: GET http://[redacted]@h/x?AUTH=[redacted] \
                      then 'https://h/y?token=[redacted]'";
        assert_eq!(url_secrets(logged), masked);
    }

    #[test]
    fn media_server_credentials_in_a_query_are_masked() {
        let logged = "GET http://pms:32400/x?a=1&X-Plex-Token=abc failed; \
                      http://jf/Videos/1/stream?Static=true&api_key=k1; \
                      http://im/thumb?size=preview&apiKey=k2";
        let masked = url_secrets(logged);
        for secret in ["abc", "k1", "k2"] {
            assert!(!masked.contains(secret), "{masked}");
        }
        assert!(masked.contains("X-Plex-Token=[redacted]"), "{masked}");
    }

    #[test]
    fn addresses_without_secrets_and_lookalikes_stay_as_they_are() {
        for text in [
            "https://radio.example/stream.mp3",
            "https://mastodon.example/@luca/feed",
            "https://h/x?author=me&passage=2&oauth=1",
            "no address here: auth is a word",
            "Zażółć gęślą — jaźń",
            "",
        ] {
            assert_eq!(url_secrets(text), text);
        }
    }

    #[test]
    fn the_host_has_no_user_information() {
        let with_user = "http://luca:s3cret@radio.example:8000/live";
        assert_eq!(host_of(with_user), "radio.example:8000");
        assert_eq!(
            host_of("https://radio.example/stream?auth=x"),
            "radio.example"
        );
        assert_eq!(host_of("radio.example/live"), "radio.example");
    }
}
