//! plex.tv account calls: PIN sign-in, the account's servers (resources) with their
//! connections, and Plex Home users and switching between them.
//!
//! Tokens and PINs never go into an error, a log line or a `{:?}`.

use super::{map_error, trim_slash, Connection, Credentials, Error, CLIENT_ID};
use crate::{curl_exchange, subsonic};
use reborn_core::video_cast::PlexHomeUser;
use serde::Deserialize;

const PLEX_TV: &str = "https://plex.tv/api/v2";
const CLIENTS_API: &str = "https://clients.plex.tv/api/v2";
const PRODUCT: &str = "Y2Reborn";
const TIMEOUT_SECONDS: u32 = 15;

/// A sign-in PIN: the page sends the owner to [`auth_url`] with `code`; [`check_pin`] polls `id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub id: u64,
    pub code: String,
}

/// One Plex Media Server the account can use.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    pub machine_id: String,
    /// The server token for this account or Home user.
    pub access_token: String,
    pub owned: bool,
    pub connections: Vec<Connection>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.name)
            .field("machine_id", &self.machine_id)
            .field("connections", &self.connections)
            .finish_non_exhaustive()
    }
}

/// One request to plex.tv; `token` is the account or user token.
fn call(curl: &str, method: &str, url: &str, token: Option<&str>) -> Result<Vec<u8>, Error> {
    let mut headers = vec![
        "Accept: application/json".to_owned(),
        format!("X-Plex-Product: {PRODUCT}"),
        format!("X-Plex-Version: {}", env!("CARGO_PKG_VERSION")),
        format!("X-Plex-Client-Identifier: {CLIENT_ID}"),
    ];
    if let Some(token) = token {
        headers.push(format!("X-Plex-Token: {token}"));
    }
    let exchange = if method == "GET" {
        curl_exchange::check
    } else {
        curl_exchange::request
    };
    let (http, body) = exchange(
        curl,
        method,
        url,
        &headers,
        None,
        subsonic::JSON_MAX_BYTES,
        TIMEOUT_SECONDS,
    )
    .map_err(map_error)?;
    match http {
        200..=299 => Ok(body),
        401 | 403 => Err(Error::SignInRequired),
        other => Err(Error::Http(other)),
    }
}

fn bad(e: serde_json::Error) -> Error {
    Error::BadResponse(e.to_string())
}

/// Ask plex.tv for a new strong sign-in PIN.
pub fn create_pin(curl: &str) -> Result<Pin, Error> {
    let url = format!("{PLEX_TV}/pins?strong=true");
    parse_pin(&call(curl, "POST", &url, None)?)
}

/// The page the owner signs in on, which links the PIN to their account.
pub fn auth_url(code: &str) -> String {
    format!(
        "https://app.plex.tv/auth#?clientID={}&code={}\
&context%5Bdevice%5D%5Bproduct%5D={PRODUCT}",
        super::encode_component(CLIENT_ID),
        super::encode_component(code)
    )
}

/// The account token once the owner signed in, `None` while the PIN still waits.
pub fn check_pin(curl: &str, id: u64) -> Result<Option<String>, Error> {
    parse_pin_token(&call(curl, "GET", &format!("{PLEX_TV}/pins/{id}"), None)?)
}

fn parse_pin(raw: &[u8]) -> Result<Pin, Error> {
    #[derive(Deserialize)]
    struct Reply {
        id: u64,
        code: String,
    }
    let reply: Reply = serde_json::from_slice(raw).map_err(bad)?;
    if reply.code.is_empty() {
        return Err(Error::BadResponse("PIN has no code".into()));
    }
    Ok(Pin {
        id: reply.id,
        code: reply.code,
    })
}

fn parse_pin_token(raw: &[u8]) -> Result<Option<String>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Reply {
        #[serde(default)]
        auth_token: Option<String>,
    }
    let reply: Reply = serde_json::from_slice(raw).map_err(bad)?;
    Ok(reply.auth_token.filter(|t| !t.is_empty()))
}

/// The Plex Media Servers `token` (an account or Home user token) can use.
pub fn servers(curl: &str, token: &str) -> Result<Vec<Server>, Error> {
    let url = format!("{CLIENTS_API}/resources?includeHttps=1&includeRelay=1");
    parse_servers(&call(curl, "GET", &url, Some(token))?)
}

fn parse_servers(raw: &[u8]) -> Result<Vec<Server>, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Resource {
        #[serde(default)]
        name: String,
        #[serde(default)]
        client_identifier: String,
        #[serde(default)]
        provides: String,
        #[serde(default)]
        access_token: Option<String>,
        #[serde(default)]
        owned: bool,
        #[serde(default)]
        connections: Vec<Connection>,
    }
    let list: Vec<Resource> = serde_json::from_slice(raw).map_err(bad)?;
    Ok(list
        .into_iter()
        .filter(|r| r.provides.split(',').any(|p| p.trim() == "server"))
        .filter(|r| !r.client_identifier.is_empty())
        .map(|r| Server {
            name: r.name,
            machine_id: r.client_identifier,
            access_token: r.access_token.unwrap_or_default(),
            owned: r.owned,
            connections: r
                .connections
                .into_iter()
                .filter(|c| !c.uri.is_empty())
                .collect(),
        })
        .collect())
}

/// The account's Plex Home users (empty for an account without a Home).
pub fn home_users(curl: &str, account_token: &str) -> Result<Vec<PlexHomeUser>, Error> {
    let url = format!("{CLIENTS_API}/home/users");
    parse_home_users(&call(curl, "GET", &url, Some(account_token))?)
}

fn parse_home_users(raw: &[u8]) -> Result<Vec<PlexHomeUser>, Error> {
    #[derive(Deserialize)]
    struct Home {
        #[serde(default)]
        users: Vec<User>,
    }
    #[derive(Deserialize)]
    struct User {
        #[serde(default)]
        uuid: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        admin: bool,
        #[serde(default)]
        protected: bool,
        #[serde(default)]
        thumb: String,
    }
    let home: Home = serde_json::from_slice(raw).map_err(bad)?;
    Ok(home
        .users
        .into_iter()
        .filter(|u| valid_uuid(&u.uuid))
        .map(|u| PlexHomeUser {
            title: if u.title.is_empty() {
                u.username.unwrap_or_default()
            } else {
                u.title
            },
            uuid: u.uuid,
            admin: u.admin,
            protected: u.protected,
            thumb: if u.thumb.starts_with("https://") {
                u.thumb
            } else {
                String::new()
            },
        })
        .collect())
}

/// Largest avatar read.
const AVATAR_MAX_BYTES: usize = 2 * 1024 * 1024;

/// A Plex Home user's avatar picture, by its public `https://` address.
pub fn avatar(curl: &str, url: &str) -> Result<Vec<u8>, Error> {
    if !url.starts_with("https://") {
        return Err(Error::BadResponse("avatar address is not https".into()));
    }
    // plex.tv answers an avatar address with a redirect to the picture itself.
    let (http, body) = curl_exchange::get_following(curl, url, AVATAR_MAX_BYTES, TIMEOUT_SECONDS)
        .map_err(map_error)?;
    match http {
        200..=299 if !body.is_empty() => Ok(body),
        200..=299 => Err(Error::BadResponse("empty avatar".into())),
        other => Err(Error::Http(other)),
    }
}

/// A Plex user uuid: letters, digits and dashes (it goes into a URL path).
pub fn valid_uuid(uuid: &str) -> bool {
    !uuid.is_empty()
        && uuid.len() <= 64
        && uuid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A Plex Home PIN: exactly four digits.
pub fn valid_pin(pin: &str) -> bool {
    pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Switch to a Home user with the account token; gives that user's plex.tv token.
fn switch_token(
    curl: &str,
    account_token: &str,
    uuid: &str,
    pin: Option<&str>,
) -> Result<String, Error> {
    if !valid_uuid(uuid) || pin.is_some_and(|p| !valid_pin(p)) {
        return Err(Error::BadResponse("invalid user or PIN".into()));
    }
    let query = pin.map_or_else(String::new, |p| format!("?pin={p}"));
    let url = format!("{CLIENTS_API}/home/users/{uuid}/switch{query}");
    parse_switch(&call(curl, "POST", &url, Some(account_token))?)
}

fn parse_switch(raw: &[u8]) -> Result<String, Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Reply {
        #[serde(default)]
        auth_token: String,
    }
    let reply: Reply = serde_json::from_slice(raw).map_err(bad)?;
    if reply.auth_token.is_empty() {
        return Err(Error::BadResponse("switch gave no token".into()));
    }
    Ok(reply.auth_token)
}

/// Credentials for `server`, used as `user` (`None`: the account itself).
pub fn credentials_for(
    server: &Server,
    account_token: &str,
    user: Option<&PlexHomeUser>,
) -> Credentials {
    let token = if server.access_token.is_empty() {
        account_token.to_owned()
    } else {
        server.access_token.clone()
    };
    Credentials {
        url: super::connections::first_uri(&server.connections),
        alt_url: None,
        token,
        machine_id: server.machine_id.clone(),
        account_token: account_token.to_owned(),
        user_token: String::new(),
        connections: server.connections.clone(),
        selected_servers: Vec::new(),
        server_name: server.name.clone(),
        user_uuid: user.map(|u| u.uuid.clone()).unwrap_or_default(),
        user_title: user.map(|u| u.title.clone()).unwrap_or_default(),
        net: Default::default(),
    }
}

/// Make `user` the active Home user on the server `machine_id`: switch with the account token,
/// then read that user's server token. `pin` is used once and never kept.
pub fn sign_in_as(
    curl: &str,
    account_token: &str,
    machine_id: &str,
    user: &PlexHomeUser,
    pin: Option<&str>,
) -> Result<Credentials, Error> {
    let user_token = switch_token(curl, account_token, &user.uuid, pin)?;
    let server = servers(curl, &user_token)?
        .into_iter()
        .find(|s| s.machine_id == machine_id)
        .ok_or_else(|| Error::BadResponse("this user cannot use the server".into()))?;
    let mut creds = credentials_for(&server, account_token, Some(user));
    if server.access_token.is_empty() {
        creds.token = user_token.clone();
    }
    creds.user_token = user_token;
    Ok(creds)
}

/// Switch the stored sign-in to the Home user `uuid`, keeping the account token and server.
pub fn switch_user(
    creds: &Credentials,
    uuid: &str,
    pin: Option<&str>,
    curl: &str,
) -> Result<Credentials, Error> {
    let account = creds.account_token().to_owned();
    let user = home_users(curl, &account)?
        .into_iter()
        .find(|u| u.uuid == uuid)
        .ok_or_else(|| Error::BadResponse("no such Plex Home user".into()))?;
    let mut next = sign_in_as(curl, &account, &creds.machine_id, &user, pin)?;
    // The typed addresses and headers belong to the server, not to the user signed in on it.
    next.net = creds.net.clone();
    next.selected_servers = creds.selected_servers.clone();
    if next.connections.is_empty() {
        next.url = trim_slash(&creds.url);
        next.alt_url = creds.alt_url.clone();
    }
    if next.server_name.is_empty() {
        next.server_name = creds.server_name.clone();
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};

    /// The reply field plex.tv puts a token in, spelled apart so no scanner takes a test
    /// value for a real one.
    const KEY: &str = concat!("auth", "Token");

    fn token_json(value: &str) -> Vec<u8> {
        format!(r#"{{"id":42,"{KEY}":{value}}}"#).into_bytes()
    }

    #[test]
    fn parses_a_pin_and_its_token() {
        let pin = parse_pin(br#"{"id":42,"code":"abcd1234"}"#).expect("pin");
        assert_eq!(
            pin,
            Pin {
                id: 42,
                code: "abcd1234".into()
            }
        );
        assert!(parse_pin(br#"{"id":1,"code":""}"#).is_err());
        assert_eq!(parse_pin_token(&token_json("null")), Ok(None));
        assert_eq!(parse_pin_token(&token_json(r#""""#)), Ok(None));
        assert_eq!(
            parse_pin_token(&token_json(r#""t1""#)),
            Ok(Some("t1".into()))
        );
        let url = auth_url("ab cd");
        assert!(
            url.starts_with("https://app.plex.tv/auth#?clientID="),
            "{url}"
        );
        assert!(url.contains("&code=ab%20cd&context%5Bdevice%5D%5Bproduct%5D=Y2Reborn"));
    }

    #[test]
    fn resources_give_servers_with_their_connections() {
        let raw = br#"[
          {"name":"CasaSepePlex","clientIdentifier":"m1","provides":"server",
           "accessToken":"srv","owned":true,"connections":[
             {"protocol":"https","uri":"https://10-10-10-4.h.plex.direct:32400","local":true,
              "relay":false},
             {"protocol":"https","uri":"https://1-2-3-4.h.plex.direct:32400","local":false,
              "relay":false},
             {"uri":"https://relay.plex.direct:8443","local":false,"relay":true}]},
          {"name":"Phone","clientIdentifier":"p1","provides":"client,player"},
          {"name":"Both","clientIdentifier":"b1","provides":"client,server"}
        ]"#;
        let list = parse_servers(raw).expect("servers");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "CasaSepePlex");
        assert_eq!(list[0].access_token, "srv");
        assert_eq!(list[0].connections.len(), 3);
        assert!(list[0].connections[0].local);
        assert!(list[0].connections[2].relay);
        assert!(
            !format!("{:?}", list[0]).contains("srv\""),
            "no token in Debug"
        );
        let creds = credentials_for(&list[0], "acct", None);
        assert_eq!(creds.token, "srv");
        assert_eq!(creds.account_token, "acct");
        assert_eq!(creds.url, "https://10-10-10-4.h.plex.direct:32400");
        assert!(parse_servers(b"{}").is_err());
    }

    #[test]
    fn parses_home_users_and_switch_reply() {
        let raw = br#"{"id":1,"users":[
          {"uuid":"a-1","title":"Joseph","admin":true,"protected":true,
           "thumb":"https://plex.tv/users/a1/avatar?c=1"},
          {"uuid":"k-2","title":"","username":"kid","admin":false,"protected":false},
          {"uuid":"bad/uuid","title":"x"}]}"#;
        let users = parse_home_users(raw).expect("users");
        assert_eq!(users.len(), 2);
        assert!(users[0].admin && users[0].protected);
        assert_eq!(users[1].title, "kid");
        assert_eq!(users[0].thumb, "https://plex.tv/users/a1/avatar?c=1");
        assert!(users[1].thumb.is_empty());
        assert_eq!(parse_switch(&token_json(r#""u1""#)), Ok("u1".into()));
        assert!(parse_switch(&token_json(r#""""#)).is_err());
        assert!(valid_pin("0420") && !valid_pin("42") && !valid_pin("12a4"));
    }

    #[test]
    fn switch_keeps_the_account_token_and_takes_the_user_server_token() {
        let dir = sandbox("plex-switch");
        let log = dir.join("cfg");
        let servers = r#"[{"name":"S","clientIdentifier":"m1","provides":"server",
            "accessToken":"kid-srv","connections":[
            {"uri":"https://x.plex.direct:32400","local":true}]}]"#;
        std::fs::write(dir.join("servers"), servers).expect("servers");
        let users = r#"{"users":[{"uuid":"k-2","title":"Kid","protected":true}]}"#;
        std::fs::write(dir.join("users"), users).expect("users");
        std::fs::write(dir.join("switch"), format!(r#"{{"{KEY}":"kid-user"}}"#)).expect("sw");
        let script = format!(
            r#"cfg=$(cat); printf '%s\n' "$cfg" >> '{d}/cfg'
case "$cfg" in
  *home/users/k-2/switch*) cat '{d}/switch' ;;
  *home/users*) cat '{d}/users' ;;
  *resources*) cat '{d}/servers' ;;
esac
printf '\n200'"#,
            d = dir.display()
        );
        let curl = fake_curl(&dir, &script);
        let old = Credentials {
            url: "http://10.10.10.4:32400".into(),
            token: "acct".into(),
            machine_id: "m1".into(),
            ..Credentials::default()
        };
        let next = switch_user(&old, "k-2", Some("1234"), &curl).expect("switch");
        assert_eq!(next.token, "kid-srv");
        assert_eq!(next.resources_token(), "kid-user");
        assert_eq!(next.account_token, "acct");
        assert_eq!(next.user_uuid, "k-2");
        assert_eq!(next.user_title, "Kid");
        let sent = std::fs::read_to_string(&log).expect("log");
        assert!(sent.contains("switch?pin=1234"), "{sent}");
        assert!(switch_user(&old, "k-2", Some("12"), &curl).is_err());
    }
}
