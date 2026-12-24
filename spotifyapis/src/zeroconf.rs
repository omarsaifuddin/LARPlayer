//! Signs Spotify's own player, Soloist, in as this account, through the local ZeroConf endpoint
//! a Spotify app calls when someone picks the device from its list. From Sonora's `soloist` crate.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use prost::Message as _;
use serde::Deserialize;

use crate::Session;

/// The ZeroConf protocol version Spotify's apps send.
const VERSION: &str = "2.10.0";

/// The token type that carries an [`AuthToken`] in the clear rather than an encrypted blob.
const AUTH_TOKEN: &str = "auth_token";

/// The status ZeroConf answers with once the device has taken the sign-in.
const OK: i64 = 101;

/// Deadline for each request to the local endpoint.
const TIMEOUT: Duration = Duration::from_secs(15);

/// The part of the device's `getInfo` answer that pairing reads.
#[derive(Deserialize)]
struct Info {
    #[serde(rename = "authInfo", default)]
    auth_info: String,
}

/// The device's answer to `addUser`.
#[derive(Deserialize)]
struct Added {
    status: i64,
    #[serde(rename = "statusString", default)]
    said: String,
}

/// What the device wants a code for, base64 encoded in `getInfo`.
#[derive(Clone, PartialEq, prost::Message)]
struct AuthInfo {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    client_id: String,
    #[prost(message, optional, tag = "3")]
    info: Option<Kind>,
}

/// The kind of code the device can redeem.
#[derive(Clone, PartialEq, prost::Message)]
struct Kind {
    #[prost(message, optional, tag = "1")]
    dpop_bound: Option<DpopBoundAuthCodeInfo>,
}

/// A code bound to the device's DPoP key and PKCE verifier.
#[derive(Clone, PartialEq, prost::Message)]
struct DpopBoundAuthCodeInfo {
    #[prost(string, tag = "1")]
    jkt: String,
    #[prost(string, tag = "2")]
    pkce_code_challenge: String,
}

/// The code handed back for the request named by `auth_info_id`.
#[derive(Clone, PartialEq, prost::Message)]
struct AuthToken {
    #[prost(string, tag = "1")]
    auth_info_id: String,
    #[prost(message, optional, tag = "10")]
    dpop_bound: Option<DpopBoundAuthCode>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct DpopBoundAuthCode {
    #[prost(string, tag = "1")]
    value: String,
}

/// Asks the device listening on `port` what code it needs, has Spotify issue one for this
/// account and hands it over. The device signs in before it answers, so `Ok` means it holds
/// a session. It still writes the sign-in to its store afterwards.
pub async fn sign_in(session: &Session, port: u16) -> Result<()> {
    let asked = asked(port).await?;
    let bound = asked
        .info
        .and_then(|kind| kind.dpop_bound)
        .context("the device asks for a kind of code LARPlayer cannot issue")?;
    let code = session
        .pairing_code(&asked.client_id, &bound.pkce_code_challenge, &bound.jkt)
        .await
        .context("cannot issue a pairing code")?;
    hand_over(port, session.username(), asked.id, code).await
}

/// What the device listening on `port` wants a code for.
async fn asked(port: u16) -> Result<AuthInfo> {
    let info: Info = client()?
        .get(url(port))
        .query(&[("action", "getInfo"), ("version", VERSION)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
        .context("cannot read what the device asks for")?;
    ensure!(!info.auth_info.is_empty(), "the device asks for no code");
    Ok(AuthInfo::decode(
        STANDARD.decode(&info.auth_info)?.as_slice(),
    )?)
}

/// Gives the device its code, and `username` to sign in as.
async fn hand_over(port: u16, username: &str, id: String, code: String) -> Result<()> {
    let token = AuthToken {
        auth_info_id: id,
        dpop_bound: Some(DpopBoundAuthCode { value: code }),
    };
    let added: Added = client()?
        .post(url(port))
        .form(&[
            ("action", "addUser"),
            ("userName", username),
            ("blob", &STANDARD.encode(token.encode_to_vec())),
            ("tokenType", AUTH_TOKEN),
            ("version", VERSION),
        ])
        .send()
        .await?
        .json()
        .await
        .context("cannot read the device's answer")?;
    ensure!(
        added.status == OK,
        "the device turned the sign-in down: {} {}",
        added.status,
        added.said
    );
    Ok(())
}

fn client() -> Result<reqwest::Client> {
    crate::http::initialize_tls();
    Ok(reqwest::Client::builder()
        .no_proxy()
        .timeout(TIMEOUT)
        .build()?)
}

fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/zc")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    /// A device that gives each of `answers` to one request, and hands back what it was sent.
    async fn device(answers: Vec<String>) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let heard = tokio::spawn(async move {
            let mut heard = Vec::new();
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                loop {
                    let text = String::from_utf8_lossy(&request).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|line| line.to_lowercase().strip_prefix("content-length: ")?.parse().ok());
                        if body.len() >= length.unwrap_or(0) {
                            heard.push(text);
                            break;
                        }
                    }
                    socket.read_buf(&mut request).await.unwrap();
                }
                let head = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", answer.len());
                socket.write_all((head + &answer).as_bytes()).await.unwrap();
            }
            heard
        });
        (port, heard)
    }

    #[tokio::test]
    async fn a_device_says_what_it_needs_and_takes_the_code() {
        let wants = AuthInfo {
            id: "request".into(),
            client_id: "client".into(),
            info: Some(Kind {
                dpop_bound: Some(DpopBoundAuthCodeInfo {
                    jkt: "thumbprint".into(),
                    pkce_code_challenge: "challenge".into(),
                }),
            }),
        };
        let info = format!(r#"{{"status":101,"authInfo":"{}"}}"#, STANDARD.encode(wants.encode_to_vec()));
        let (port, heard) = device(vec![info, r#"{"status":101}"#.into()]).await;
        assert_eq!(asked(port).await.unwrap(), wants);
        hand_over(port, "me", wants.id, "code".into()).await.unwrap();

        let heard = heard.await.unwrap();
        assert!(heard[0].starts_with("GET /zc?action=getInfo&version=2.10.0 "));
        assert!(heard[1].starts_with("POST /zc ") && heard[1].contains("action=addUser&userName=me&blob="));
        let blob = heard[1].split("blob=").nth(1).unwrap().split('&').next().unwrap();
        let blob = percent_encoding::percent_decode_str(blob).decode_utf8().unwrap();
        let token = AuthToken::decode(STANDARD.decode(blob.as_bytes()).unwrap().as_slice()).unwrap();
        assert_eq!((token.auth_info_id.as_str(), token.dpop_bound.unwrap().value.as_str()), ("request", "code"));
    }

    #[tokio::test]
    async fn a_device_can_turn_the_sign_in_down() {
        let (port, _heard) = device(vec![r#"{"status":202,"statusString":"ERROR-LOGIN-FAILED"}"#.into()]).await;
        let error = hand_over(port, "me", "request".into(), "code".into()).await.unwrap_err();
        assert!(error.to_string().contains("202 ERROR-LOGIN-FAILED"), "{error:#}");
    }
}
