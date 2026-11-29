//! Test harness of the accounts tests (SPEC-0120): a built server, minted gateway tokens,
//! people signed in through the engine, plain request helpers.

use super::engine::{Accounts, ChangeRequest, LoginOutcome};
use crate::config::ServerConfig;
use crate::keys;
use crate::state::AppState;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

pub(super) const PW: &str = "correct horse battery";

pub(super) struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    pub fn header(&self, name: &str) -> String {
        self.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string()
    }

    pub fn location(&self) -> String {
        self.header("location")
    }

    /// Every `Set-Cookie` line.
    pub fn cookies(&self) -> Vec<String> {
        self.headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(str::to_string)
            .collect()
    }

    /// The `name=value` pair of the `Set-Cookie` line of `name`, if any.
    pub fn cookie_pair(&self, name: &str) -> Option<String> {
        self.cookies()
            .into_iter()
            .find(|c| c.starts_with(&format!("{name}=")))
            .map(|c| c.split(';').next().unwrap_or_default().to_string())
    }

    /// The full `Set-Cookie` line of `name`.
    pub fn cookie_line(&self, name: &str) -> Option<String> {
        self.cookies().into_iter().find(|c| c.starts_with(&format!("{name}=")))
    }

    /// The value of the LAST hidden input of that name: the form of the body, after the sign
    /// out form of the top bar.
    pub fn field_last(&self, name: &str) -> String {
        self.body
            .rsplit(&format!("name=\"{name}\" value=\""))
            .next()
            .filter(|_| self.body.contains(&format!("name=\"{name}\" value=\"")))
            .and_then(|s| s.split('"').next())
            .unwrap_or_default()
            .to_string()
    }

    /// The value of a hidden input of the page (the first one of that name).
    pub fn field(&self, name: &str) -> String {
        self.body
            .split(&format!("name=\"{name}\" value=\""))
            .nth(1)
            .and_then(|s| s.split('"').next())
            .unwrap_or_default()
            .to_string()
    }
}

pub(super) struct Kit {
    pub app: Router,
    pub state: Arc<AppState>,
    key: PathBuf,
    _dir: tempfile::TempDir,
}

impl Kit {
    /// A server trusting a fresh gateway key; `admins` is `auth.admins`, `base` the public
    /// base URL (`None` keeps the default).
    pub async fn new(admins: &[&str], base: Option<&str>) -> Kit {
        Self::with_config(admins, |c| {
            if let Some(b) = base {
                c.server.public_base_url = b.to_string();
            }
        })
        .await
    }

    pub async fn with_config(admins: &[&str], tweak: impl FnOnce(&mut ServerConfig)) -> Kit {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (key, public) = keys::write_keypair(root.join("keys")).unwrap();
        let mut c = ServerConfig::default();
        c.auth.jwt.public_key_path = public.display().to_string();
        c.infra.meta.dir = root.join("volumes").display().to_string();
        c.infra.blob.dir = root.join("blobs").display().to_string();
        c.infra.admin.path = root.join("admin.db").display().to_string();
        c.auth.admins = admins.iter().map(|a| a.to_string()).collect();
        tweak(&mut c);
        let (app, state) = crate::app::build_with_state(c).await.unwrap();
        Kit { app, state, key, _dir: dir }
    }

    pub fn accounts(&self) -> Accounts {
        Accounts::for_state(&self.state).expect("an admin store with accounts")
    }

    pub fn token(&self, email: &str) -> String {
        keys::mint_token_from_file(
            &self.key,
            email,
            keys::DEFAULT_ISSUER,
            keys::DEFAULT_CLAIM,
            3600,
        )
        .unwrap()
    }

    /// A user with a chosen password already changed from the one time one, signed in:
    /// returns the session identifier (the cookie value).
    pub async fn signed_in(&self, email: &str, admin: bool) -> String {
        let acc = self.accounts();
        let (_, otp) = acc.create_user(email, admin).await.unwrap();
        let LoginOutcome::Ok(first) = acc.login(email, &otp, None, "t").await.unwrap() else {
            panic!("sign in refused")
        };
        let me = acc.session_user(&first.session_id).await.unwrap().unwrap();
        let req = ChangeRequest { user: &me, current: &otp, new: PW, confirm: PW };
        acc.change_password(&req, "t").await.unwrap();
        first.session_id
    }

    pub async fn send(&self, req: Request<Body>) -> Answer {
        let r = self.app.clone().oneshot(req).await.unwrap();
        let status = r.status();
        let headers = r.headers().clone();
        let bytes = to_bytes(r.into_body(), usize::MAX).await.unwrap();
        Answer { status, headers, body: String::from_utf8_lossy(&bytes).into_owned() }
    }

    /// One request with free headers and a form or JSON body.
    pub async fn call(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Answer {
        let mut b = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        self.send(b.body(Body::from(body.to_string())).unwrap()).await
    }

    pub async fn get(&self, uri: &str, headers: &[(&str, &str)]) -> Answer {
        self.call(Method::GET, uri, headers, "").await
    }

    /// A form post: `fields` urlencoded, `cookie` as the `Cookie` header, `extra` more headers.
    pub async fn post_form(
        &self,
        uri: &str,
        cookie: &str,
        fields: &[(&str, &str)],
        extra: &[(&str, &str)],
    ) -> Answer {
        let body =
            url::form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
        let mut h = vec![("Content-Type", "application/x-www-form-urlencoded"), ("Cookie", cookie)];
        h.extend_from_slice(extra);
        self.call(Method::POST, uri, &h, &body).await
    }

    /// A login or setup page fetched with no session: the `fsa_csrf` cookie pair and the token.
    pub async fn pre_session(&self, uri: &str) -> (String, String) {
        let page = self.get(uri, &[HTML]).await;
        (page.cookie_pair("fsa_csrf").expect("the page sets fsa_csrf"), page.field("csrf_token"))
    }

    /// A sign in through the page: returns the answer.
    pub async fn login(&self, email: &str, password: &str, next: &str, addr: &str) -> Answer {
        let (cookie, token) = self.pre_session("/login").await;
        self.post_form(
            "/login",
            &cookie,
            &[("email", email), ("password", password), ("next", next), ("csrf_token", &token)],
            &[("X-Forwarded-For", addr)],
        )
        .await
    }

    /// `Cookie` header value for a session.
    pub fn cookie(sid: &str) -> String {
        format!("fsa_session={sid}")
    }
}

pub(super) const HTML: (&str, &str) = ("Accept", "text/html,application/xhtml+xml");
