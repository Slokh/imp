//! Browser sessions live on the trusted launcher origin, never on an Imprint's origin.

use nanocode_http::{StatusCode as Status, server::Reply, types::HeaderValue};
use serde::Deserialize;

use super::{WEB, typed};
use crate::{discord::Id, imprints::Imprints};

const COOKIE: &str = "__Host-imp_browser";
const SESSION_SECONDS: i64 = 30 * 24 * 60 * 60;
const CONTEXT: &str = "imp browser session v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Resume {
    pub imprint: String,
}

pub(super) fn remember(reply: &mut Reply, imprints: &Imprints, user: Id, now: i64) {
    let token = imprints.sign(CONTEXT, &user.to_string(), now + SESSION_SECONDS);
    let cookie = format!("{COOKIE}={token}; Path=/; Max-Age={SESSION_SECONDS}; Secure; HttpOnly; SameSite=Lax");
    reply.headers.insert("set-cookie", HeaderValue::from_str(&cookie).expect("valid browser cookie"));
}

pub(super) fn player(cookie: Option<&str>, imprints: &Imprints, now: i64) -> Option<Id> {
    let token = cookie?.split(';').find_map(|pair| {
        let (name, value) = pair.trim().split_once('=')?;
        (name == COOKIE).then_some(value)
    })?;
    imprints.verify(CONTEXT, token, now)?.parse().ok().filter(|id| *id > 0)
}

pub(super) fn query<'a>(target: &'a str, key: &str) -> Option<&'a str> {
    target.split_once('?')?.1.split('&').filter_map(|entry| entry.split_once('=')).find_map(|(name, value)| (name == key).then_some(value))
}

pub(in crate::imprints) fn origin(subdomain: &str) -> String {
    format!("https://{subdomain}.{}", crate::imprints::DOMAIN)
}

pub(in crate::imprints) fn shell(id: &str, version: Option<i32>) -> Reply {
    let suffix = version.map_or_else(String::new, |n| format!("&v={n}"));
    frame(&format!("/embed?imprint={id}{suffix}"))
}

pub(in crate::imprints) fn library_shell(server: &str) -> Reply {
    frame(&format!("/library?server={server}"))
}

fn frame(path: &str) -> Reply {
    let src = path.replace('&', "&amp;");
    let body = format!(
        r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>imp</title><style>html,body,iframe{{width:100%;height:100%;margin:0;border:0;display:block;background:#181619}}</style><iframe src="{WEB}{src}" allow="fullscreen" title="imp"></iframe></html>"#
    );
    let mut response = typed(Status::OK, "text/html; charset=utf-8", body);
    response.headers.remove("access-control-allow-origin");
    response.headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-src https://open.imp.house; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    );
    response
}
