//! Browser sessions live on the trusted launcher origin, never on an Imprint's origin.

use base64::Engine as _;
use nanocode_http::{StatusCode as Status, server::Reply, types::HeaderValue};
use serde::Deserialize;

use super::{WEB, failure, typed};
use crate::{
    discord::Id,
    sites::{BASE64, Sites, db::Site},
};

const COOKIE: &str = "__Host-imp_browser";
const SESSION_SECONDS: i64 = 30 * 24 * 60 * 60;
const CONTEXT: &str = "imp browser session v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Resume {
    pub site: String,
}

pub(super) fn remember(reply: &mut Reply, sites: &Sites, user: Id, now: i64) {
    let claims = format!("{user}.{}", now + SESSION_SECONDS);
    let tag = BASE64.encode(sites.mac(CONTEXT, &claims).finish().as_ref());
    let cookie = format!("{COOKIE}={claims}.{tag}; Path=/; Max-Age={SESSION_SECONDS}; Secure; HttpOnly; SameSite=Lax");
    reply.headers.insert("set-cookie", HeaderValue::from_str(&cookie).expect("valid browser cookie"));
}

pub(super) fn player(cookie: Option<&str>, sites: &Sites, now: i64) -> Option<Id> {
    let token = cookie?.split(';').find_map(|pair| {
        let (name, value) = pair.trim().split_once('=')?;
        (name == COOKIE).then_some(value)
    })?;
    if token.len() > 100 {
        return None;
    }
    let (claims, signature) = token.rsplit_once('.')?;
    let (user, until) = claims.split_once('.')?;
    if until.parse::<i64>().ok()? <= now || sites.mac(CONTEXT, claims).verify(&BASE64.decode(signature).ok()?).is_err() {
        return None;
    }
    user.parse().ok().filter(|id| *id > 0)
}

pub(super) fn query<'a>(target: &'a str, key: &str) -> Option<&'a str> {
    target.split_once('?')?.1.split('&').filter_map(|entry| entry.split_once('=')).find_map(|(name, value)| (name == key).then_some(value))
}

pub(super) fn version(target: &str) -> Option<i32> {
    let v = query(target, "v")?;
    let n = v.parse::<i32>().ok()?;
    (n > 0 && n.to_string() == v).then_some(n)
}

pub(in crate::sites) fn frame_origin(site: &Site) -> String {
    format!("https://{}.{}", site.subdomain, crate::sites::DOMAIN)
}

pub(super) fn frame_path(id: &str, version: Option<i32>) -> String {
    let suffix = version.map_or_else(String::new, |n| format!("&v={n}"));
    format!("/embed?site={id}{suffix}")
}

pub(super) fn canonical_url(site: &Site, version: Option<i32>) -> String {
    let mut url = crate::sites::url(site);
    if let Some(v) = version {
        url.push_str(&format!("v/{v}/"));
    }
    url
}

pub(in crate::sites) fn hub_redirect(subdomain: &str) -> Reply {
    let mut reply = failure(Status::TEMPORARY_REDIRECT, "Open the server library");
    reply.headers.insert("location", HeaderValue::from_str(&crate::sites::server_url(subdomain)).expect("validated server URL"));
    reply
}

pub(super) fn redirect(site: &Site, version: Option<i32>) -> Reply {
    let mut reply = failure(Status::TEMPORARY_REDIRECT, "Open the Imprint");
    reply.headers.insert("location", HeaderValue::from_str(&canonical_url(site, version)).expect("validated Imprint URL"));
    reply
}

pub(in crate::sites) fn shell(id: &str, version: Option<i32>) -> Reply {
    frame(&frame_path(id, version))
}

pub(in crate::sites) fn catalog_shell(server: &str) -> Reply {
    frame(&format!("/catalog?server={server}"))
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
