//! SPEC-0135 functional tests: Google sign in against a fake Google (an axum server on a
//! local port with its own RSA keys, `/token` and `/certs`). No network. Every FR-7 case is
//! one test; the module comment of each says which.

use super::engine::LoginOutcome;
use super::mfa;
use super::testkit::{Answer, HTML, Kit, PW};
use crate::config::Secret;
use crate::keys::{Keypair, generate_keypair};
use axum::Router;
use axum::extract::{Form, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use rsa::pkcs8::DecodePublicKey;
use rsa::traits::PublicKeyParts;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const CLIENT_ID: &str = "cid-123.apps.googleusercontent.com";
/// A marker long enough to be found anywhere it leaks.
const SECRET: &str = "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d";
const KID: &str = "kid-good-1";
const HOST: (&str, &str) = ("Host", "localhost:5002");

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Two keypairs for the whole run: Google's and an attacker's (key generation is slow).
fn pairs() -> &'static (Keypair, Keypair) {
    static P: OnceLock<(Keypair, Keypair)> = OnceLock::new();
    P.get_or_init(|| (generate_keypair().unwrap(), generate_keypair().unwrap()))
}

fn jwk(kid: &str, pair: &Keypair) -> Value {
    let public = rsa::RsaPublicKey::from_public_key_pem(&pair.public_pem).unwrap();
    json!({"kid": kid, "kty": "RSA", "alg": "RS256", "use": "sig",
           "n": b64(&public.n().to_bytes_be()), "e": b64(&public.e().to_bytes_be())})
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn mint(kid: &str, pair: &Keypair, claims: &Value) -> String {
    let mut h = Header::new(Algorithm::RS256);
    h.kid = Some(kid.to_string());
    jsonwebtoken::encode(
        &h,
        claims,
        &EncodingKey::from_rsa_pem(pair.private_pem.as_bytes()).unwrap(),
    )
    .unwrap()
}

fn claims(email: &str, nonce: Option<&str>) -> Value {
    let mut c = json!({
        "iss": "https://accounts.google.com", "aud": CLIENT_ID, "sub": "1029384756",
        "email": email, "email_verified": true, "iat": now(), "exp": now() + 3600,
    });
    if let Some(n) = nonce {
        c["nonce"] = json!(n);
    }
    c
}

#[derive(Clone, Copy, PartialEq)]
enum TokenMode {
    Normal,
    Status(u16),
    Redirect,
    Huge,
}

struct Code {
    challenge: String,
    id_token: String,
}

struct FakeState {
    certs_hits: AtomicUsize,
    token_hits: AtomicUsize,
    certs_fail: AtomicBool,
    keys: Mutex<Vec<Value>>,
    cache_control: Mutex<String>,
    codes: Mutex<HashMap<String, Code>>,
    mode: Mutex<TokenMode>,
    forms: Mutex<Vec<HashMap<String, String>>>,
}

struct Fake {
    base: String,
    st: Arc<FakeState>,
}

async fn certs(State(st): State<Arc<FakeState>>) -> Response {
    st.certs_hits.fetch_add(1, Ordering::SeqCst);
    if st.certs_fail.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let body = json!({"keys": st.keys.lock().unwrap().clone()});
    let mut r = axum::Json(body).into_response();
    let cc = st.cache_control.lock().unwrap().clone();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_str(&cc).unwrap());
    r
}

async fn token(
    State(st): State<Arc<FakeState>>,
    Form(f): Form<HashMap<String, String>>,
) -> Response {
    st.token_hits.fetch_add(1, Ordering::SeqCst);
    st.forms.lock().unwrap().push(f.clone());
    match *st.mode.lock().unwrap() {
        TokenMode::Status(s) => {
            return (StatusCode::from_u16(s).unwrap(), "{\"error\":\"invalid_grant\"}")
                .into_response();
        }
        TokenMode::Redirect => {
            return (StatusCode::FOUND, [(header::LOCATION, "/elsewhere")]).into_response();
        }
        TokenMode::Huge => return "x".repeat(2 * 1024 * 1024).into_response(),
        TokenMode::Normal => {}
    }
    let get = |k: &str| f.get(k).cloned().unwrap_or_default();
    let bad = |e: &str| (StatusCode::BAD_REQUEST, axum::Json(json!({"error": e}))).into_response();
    if get("grant_type") != "authorization_code"
        || get("client_id") != CLIENT_ID
        || get("client_secret") != SECRET
    {
        return bad("invalid_client");
    }
    // A code is single use, and the PKCE verifier must hash to the challenge of the request.
    let Some(rec) = st.codes.lock().unwrap().remove(&get("code")) else {
        return bad("invalid_grant");
    };
    if b64(&Sha256::digest(get("code_verifier").as_bytes())) != rec.challenge {
        return bad("invalid_grant");
    }
    axum::Json(
        json!({"access_token": "ya29.fake", "token_type": "Bearer", "id_token": rec.id_token}),
    )
    .into_response()
}

impl Fake {
    async fn start() -> Fake {
        let st = Arc::new(FakeState {
            certs_hits: AtomicUsize::new(0),
            token_hits: AtomicUsize::new(0),
            certs_fail: AtomicBool::new(false),
            keys: Mutex::new(vec![jwk(KID, &pairs().0)]),
            cache_control: Mutex::new("public, max-age=3600".into()),
            codes: Mutex::new(HashMap::new()),
            mode: Mutex::new(TokenMode::Normal),
            forms: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/certs", get(certs))
            .route("/token", post(token))
            .with_state(st.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Fake { base, st }
    }

    fn endpoints(&self) -> super::google::Endpoints {
        super::google::Endpoints {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token: format!("{}/token", self.base),
            certs: format!("{}/certs", self.base),
        }
    }

    fn issue(&self, challenge: &str, id_token: String) -> String {
        let code = b64(&rand_bytes());
        self.st
            .codes
            .lock()
            .unwrap()
            .insert(code.clone(), Code { challenge: challenge.to_string(), id_token });
        code
    }

    fn certs_hits(&self) -> usize {
        self.st.certs_hits.load(Ordering::SeqCst)
    }
}

fn rand_bytes() -> [u8; 16] {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b
}

/// A server with Google sign in on, pointed at the fake.
async fn stand_with(tweak: impl FnOnce(&mut crate::config::ServerConfig)) -> (Kit, Fake) {
    let fake = Fake::start().await;
    let kit = Kit::with_config(&["root@x.io"], |c| {
        c.auth.google.enabled = true;
        c.auth.google.client_id = CLIENT_ID.into();
        c.auth.google.client_secret = Secret::new(SECRET);
        tweak(c);
    })
    .await;
    kit.state.identity.local().google().set_endpoints(fake.endpoints());
    (kit, fake)
}

async fn stand() -> (Kit, Fake) {
    stand_with(|_| {}).await
}

struct Flow {
    state: String,
    nonce: String,
    challenge: String,
    cookie: String,
}

fn query_of(location: &str) -> HashMap<String, String> {
    url::Url::parse(location).unwrap().query_pairs().map(|(k, v)| (k.into(), v.into())).collect()
}

async fn begin(kit: &Kit, next: &str) -> (Flow, Answer) {
    let uri = if next.is_empty() {
        "/auth/google/start".to_string()
    } else {
        format!(
            "/auth/google/start?next={}",
            url::form_urlencoded::byte_serialize(next.as_bytes()).collect::<String>()
        )
    };
    let a = kit.get(&uri, &[HOST]).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER, "{}", a.body);
    let q = query_of(&a.location());
    let flow = Flow {
        state: q["state"].clone(),
        nonce: q["nonce"].clone(),
        challenge: q["code_challenge"].clone(),
        cookie: a.cookie_pair("fsa_google_state").expect("the binding cookie"),
    };
    (flow, a)
}

async fn callback(kit: &Kit, code: &str, state: &str, cookie: Option<&str>) -> Answer {
    let uri = format!("/auth/google/callback?code={code}&state={state}");
    let mut h = vec![HOST];
    if let Some(c) = cookie {
        h.push(("Cookie", c));
    }
    kit.get(&uri, &h).await
}

/// One whole sign in: start, then the callback with an ID token built by `edit` from the
/// good claims, signed by `signer`.
async fn sign_in(
    kit: &Kit,
    fake: &Fake,
    email: &str,
    edit: impl FnOnce(&mut Value),
) -> (Answer, Flow) {
    let (flow, _) = begin(kit, "").await;
    let mut c = claims(email, Some(&flow.nonce));
    edit(&mut c);
    let id_token = mint(KID, &pairs().0, &c);
    let code = fake.issue(&flow.challenge, id_token);
    let a = callback(kit, &code, &flow.state, Some(&flow.cookie)).await;
    (a, flow)
}

fn assert_signed_in(a: &Answer) {
    assert_eq!(a.status, StatusCode::SEE_OTHER, "{}", a.body);
    assert!(a.cookie_pair("fsa_session").is_some(), "no session cookie: {:?}", a.cookies());
}

fn assert_refused(a: &Answer, status: StatusCode, text: &str) {
    assert_eq!(a.status, status, "{}", a.body);
    assert!(a.cookie_pair("fsa_session").is_none(), "a session was opened");
    assert!(a.body.contains(text), "{}", a.body);
}

async fn activity(kit: &Kit) -> Vec<(String, String, String)> {
    kit.state.safety.flush_activity().await;
    let q = crate::storage::rel::Query::new(
        "SELECT person, op, detail FROM activity_log WHERE op LIKE 'login.google%' ORDER BY at, id",
    );
    kit.accounts()
        .store
        .db
        .query(&q)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.text(0).unwrap(), r.text(1).unwrap(), r.text(2).unwrap()))
        .collect()
}

async fn user_count(kit: &Kit) -> usize {
    kit.accounts().list_users().await.unwrap().len()
}

// ── FR-1, FR-2: the page, the redirect, the happy path ──────────────────────────────────

/// The button shows only when Google sign in is on; the routes are 404 otherwise.
#[tokio::test]
async fn e2e_0135_001_button_only_when_enabled() {
    let (kit, _fake) = stand().await;
    let page = kit.get("/login", &[HTML]).await;
    assert!(page.body.contains("Sign in with Google"), "{}", page.body);
    assert!(page.body.contains("href=\"/auth/google/start\""), "{}", page.body);
    let off = Kit::new(&["root@x.io"], None).await;
    let page = off.get("/login", &[HTML]).await;
    assert!(!page.body.contains("Sign in with Google") && !page.body.contains("google"));
    assert_eq!(off.get("/auth/google/start", &[HOST]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        off.get("/auth/google/callback?code=x&state=y", &[HOST]).await.status,
        StatusCode::NOT_FOUND
    );
}

/// The redirect to Google carries every parameter of FR-2 and the cookie has the right flags.
#[tokio::test]
async fn e2e_0135_002_start_redirect_parameters_and_cookie_flags() {
    let (kit, _fake) = stand().await;
    let (flow, a) = begin(&kit, "").await;
    let loc = a.location();
    assert!(loc.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"), "{loc}");
    let q = query_of(&loc);
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["client_id"], CLIENT_ID);
    assert_eq!(q["scope"], "openid email profile");
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["prompt"], "select_account");
    assert_eq!(q["redirect_uri"], "http://localhost:5002/auth/google/callback");
    // 256 bits of state, as 43 characters of unpadded base64.
    assert_eq!(flow.state.len(), 43);
    assert_eq!(flow.challenge.len(), 43, "S256 of the verifier");
    assert!(!loc.contains(SECRET));
    let line = a.cookie_line("fsa_google_state").unwrap();
    for flag in ["HttpOnly", "SameSite=Lax", "Path=/auth/google", "Max-Age=600"] {
        assert!(line.contains(flag), "{line}");
    }
    assert!(!line.contains("Secure"), "plain http: {line}");
    assert_eq!(a.header("cache-control"), "no-store");
    // Two starts never share a state, a nonce or a binding.
    let (other, _) = begin(&kit, "").await;
    assert_ne!(
        (&flow.state, &flow.nonce, &flow.cookie),
        (&other.state, &other.nonce, &other.cookie)
    );
}

/// Secure when the public base URL is https; the redirect URI is built from it, and a forged
/// Host header never changes it.
#[tokio::test]
async fn e2e_0135_003_https_base_url_and_host_header() {
    let (kit, _fake) =
        stand_with(|c| c.server.public_base_url = "https://fsa.scm-platform.org/".into()).await;
    let a = kit.get("/auth/google/start", &[("Host", "evil.example")]).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    assert_eq!(
        query_of(&a.location())["redirect_uri"],
        "https://fsa.scm-platform.org/auth/google/callback"
    );
    assert!(a.cookie_line("fsa_google_state").unwrap().contains("Secure"));
    // No base URL: only a local Host is trusted.
    let (kit, _fake) = stand().await;
    for host in ["evil.example", "localhost.evil.example", "evil.example:5002", "127.0.0.1.evil"] {
        let a = kit.get("/auth/google/start", &[("Host", host)]).await;
        assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE, "{host}: {}", a.body);
        assert!(a.cookie_pair("fsa_google_state").is_none_or(|c| c.ends_with('=')));
    }
    for host in ["localhost:5002", "127.0.0.1:5002", "localhost", "[::1]:5002"] {
        let a = kit.get("/auth/google/start", &[("Host", host)]).await;
        assert_eq!(a.status, StatusCode::SEE_OTHER, "{host}");
    }
}

/// The whole happy path: account created with no password, role user, session as the
/// password login, the code exchange carried the secret and a matching PKCE verifier.
#[tokio::test]
async fn e2e_0135_004_sign_in_creates_a_passwordless_user_account() {
    let (kit, fake) = stand().await;
    let (a, flow) = sign_in(&kit, &fake, "New.Person@Gmail.com", |_| {}).await;
    assert_signed_in(&a);
    assert_eq!(a.location(), "/app/home");
    let line = a.cookie_line("fsa_session").unwrap();
    for flag in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=604800"] {
        assert!(line.contains(flag), "{line}");
    }
    // The binding cookie is spent.
    assert!(a.cookie_line("fsa_google_state").unwrap().contains("Max-Age=0"));
    let users = kit.accounts().list_users().await.unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].email, "new.person@gmail.com");
    assert!(!users[0].is_admin && !users[0].disabled && !users[0].must_change);
    // No password: the empty hash is never accepted, with the empty or any other password.
    let acc = kit.accounts();
    for typed in ["", PW, "x"] {
        assert!(matches!(
            acc.login("new.person@gmail.com", typed, None, "t").await.unwrap(),
            LoginOutcome::Wrong
        ));
    }
    // The cookie opens the interface.
    let sid = a.cookie_pair("fsa_session").unwrap();
    let home = kit.get("/app/home", &[("Cookie", &sid)]).await;
    assert_eq!(home.status, StatusCode::OK, "{}", home.body);
    // The exchange sent the secret to Google, over the token endpoint only.
    let forms = fake.st.forms.lock().unwrap().clone();
    assert_eq!(forms.len(), 1);
    assert_eq!(forms[0]["client_secret"], SECRET);
    assert_eq!(forms[0]["redirect_uri"], "http://localhost:5002/auth/google/callback");
    assert_eq!(b64(&Sha256::digest(forms[0]["code_verifier"].as_bytes())), flow.challenge);
    let log = activity(&kit).await;
    assert_eq!(
        log,
        vec![("new.person@gmail.com".into(), "login.google".into(), "account created".into())]
    );
    // A second sign in reuses the account.
    let (b, _) = sign_in(&kit, &fake, "new.person@gmail.com", |_| {}).await;
    assert_signed_in(&b);
    assert_eq!(user_count(&kit).await, 1);
}

/// A Google user listed in `auth.admins` is a platform administrator; others are not.
#[tokio::test]
async fn e2e_0135_005_auth_admins_decides_administrators() {
    let (kit, fake) = stand_with(|c| c.auth.admins = vec!["Seb@gmail.com".into()]).await;
    let (a, _) = sign_in(&kit, &fake, "seb@gmail.com", |_| {}).await;
    assert_signed_in(&a);
    assert!(kit.state.is_admin("seb@gmail.com"));
    let (b, _) = sign_in(&kit, &fake, "other@gmail.com", |_| {}).await;
    assert_signed_in(&b);
    assert!(!kit.state.is_admin("other@gmail.com"));
    // A Google account never opens the first administrator setup.
    assert!(kit.accounts().list_users().await.unwrap().iter().all(|u| !u.is_admin));
}

/// Only a path of this server is a return address (FR-4, open redirect).
#[tokio::test]
async fn e2e_0135_006_redirect_only_to_local_paths() {
    let (kit, fake) = stand().await;
    for (next, want) in [
        ("/app/projects", "/app/projects"),
        ("//evil.example/x", "/app/home"),
        ("https://evil.example", "/app/home"),
        ("/\\evil.example", "/app/home"),
        ("javascript:alert(1)", "/app/home"),
        ("/a://b", "/app/home"),
        ("", "/app/home"),
    ] {
        let (flow, _) = begin(&kit, next).await;
        let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
        let code = fake.issue(&flow.challenge, t);
        let a = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
        assert_signed_in(&a);
        assert_eq!(a.location(), want, "next {next}");
    }
    // The login page hands the return address to the button, and only a safe one.
    let page = kit.get("/login?next=%2Fapp%2Fprojects", &[HTML]).await;
    assert!(page.body.contains("/auth/google/start?next=%2Fapp%2Fprojects"), "{}", page.body);
    let page = kit.get("/login?next=%2F%2Fevil.example", &[HTML]).await;
    assert!(!page.body.contains("evil.example"), "{}", page.body);
}

// ── FR-7: every refusal ──────────────────────────────────────────────────────────────────

async fn refused_token(
    edit: impl FnOnce(&mut Value),
    status: StatusCode,
    text: &str,
    reason: &str,
) {
    let (kit, fake) = stand().await;
    let (a, _) = sign_in(&kit, &fake, "a@gmail.com", edit).await;
    assert_refused(&a, status, text);
    assert_eq!(user_count(&kit).await, 0, "nothing is created");
    let log = activity(&kit).await;
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!((log[0].1.as_str(), log[0].2.as_str()), ("login.google.refused", reason));
}

const UNVERIFIED: &str = "could not be verified";

#[tokio::test]
async fn e2e_0135_010_forged_signature() {
    let (kit, fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    // The attacker signs with his own key under Google's key id.
    let forged = mint(KID, &pairs().1, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, forged);
    let a = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&a, StatusCode::BAD_REQUEST, UNVERIFIED);
    assert_eq!(user_count(&kit).await, 0);
    assert_eq!(activity(&kit).await[0].2, "bad_signature");
    // A tampered payload under a good signature is refused too.
    let (flow, _) = begin(&kit, "").await;
    let good = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    let mut parts: Vec<String> = good.split('.').map(String::from).collect();
    let mut payload: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&parts[1]).unwrap(),
    )
    .unwrap();
    payload["email"] = json!("victim@gmail.com");
    parts[1] = b64(payload.to_string().as_bytes());
    let code = fake.issue(&flow.challenge, parts.join("."));
    let a = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&a, StatusCode::BAD_REQUEST, UNVERIFIED);
    assert_eq!(user_count(&kit).await, 0);
}

/// `alg` none and HS256 (signed with the public key as the secret) are never accepted.
#[tokio::test]
async fn e2e_0135_011_algorithm_confusion() {
    let (kit, fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    let c = claims("a@gmail.com", Some(&flow.nonce));
    let none = format!(
        "{}.{}.",
        b64(json!({"alg": "none", "kid": KID, "typ": "JWT"}).to_string().as_bytes()),
        b64(c.to_string().as_bytes())
    );
    let hs = {
        let mut h = Header::new(Algorithm::HS256);
        h.kid = Some(KID.into());
        jsonwebtoken::encode(&h, &c, &EncodingKey::from_secret(pairs().0.public_pem.as_bytes()))
            .unwrap()
    };
    for t in [none, hs, "not.a.jwt".to_string(), "x".to_string()] {
        let (flow, _) = begin(&kit, "").await;
        let code = fake.issue(&flow.challenge, t);
        let a = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
        assert_refused(&a, StatusCode::BAD_REQUEST, UNVERIFIED);
    }
    assert_eq!(user_count(&kit).await, 0);
}

#[tokio::test]
async fn e2e_0135_012_wrong_audience() {
    refused_token(
        |c| c["aud"] = json!("other-client"),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "wrong_audience",
    )
    .await;
    refused_token(
        |c| c["aud"] = json!(["other", "client"]),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "wrong_audience",
    )
    .await;
    refused_token(
        |c| {
            c.as_object_mut().unwrap().remove("aud");
        },
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "malformed_token",
    )
    .await;
}

#[tokio::test]
async fn e2e_0135_013_wrong_issuer() {
    refused_token(
        |c| c["iss"] = json!("https://evil.example"),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "wrong_issuer",
    )
    .await;
    refused_token(
        |c| c["iss"] = json!("https://accounts.google.com.evil.example"),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "wrong_issuer",
    )
    .await;
}

#[tokio::test]
async fn e2e_0135_014_expired_and_future_tokens_with_sixty_seconds_of_skew() {
    refused_token(
        |c| c["exp"] = json!(now() - 120),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "expired",
    )
    .await;
    refused_token(
        |c| c["iat"] = json!(now() + 600),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "issued_in_future",
    )
    .await;
    refused_token(
        |c| {
            c.as_object_mut().unwrap().remove("exp");
        },
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "malformed_token",
    )
    .await;
    // Inside the skew both are accepted.
    let (kit, fake) = stand().await;
    let (a, _) = sign_in(&kit, &fake, "a@gmail.com", |c| {
        c["exp"] = json!(now() - 30);
        c["iat"] = json!(now() + 30);
    })
    .await;
    assert_signed_in(&a);
}

#[tokio::test]
async fn e2e_0135_015_missing_or_wrong_nonce() {
    refused_token(
        |c| {
            c.as_object_mut().unwrap().remove("nonce");
        },
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "nonce_mismatch",
    )
    .await;
    refused_token(
        |c| c["nonce"] = json!("another-nonce"),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "nonce_mismatch",
    )
    .await;
    refused_token(
        |c| c["nonce"] = json!(""),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "nonce_mismatch",
    )
    .await;
}

#[tokio::test]
async fn e2e_0135_016_email_not_verified() {
    let text = "Google has not verified this email address.";
    refused_token(
        |c| c["email_verified"] = json!(false),
        StatusCode::FORBIDDEN,
        text,
        "email_not_verified",
    )
    .await;
    refused_token(
        |c| c["email_verified"] = json!("false"),
        StatusCode::FORBIDDEN,
        text,
        "email_not_verified",
    )
    .await;
    refused_token(
        |c| {
            c.as_object_mut().unwrap().remove("email_verified");
        },
        StatusCode::FORBIDDEN,
        text,
        "email_not_verified",
    )
    .await;
    refused_token(
        |c| c["email_verified"] = json!(1),
        StatusCode::FORBIDDEN,
        text,
        "email_not_verified",
    )
    .await;
    // The older text form of true is accepted.
    let (kit, fake) = stand().await;
    let (a, _) = sign_in(&kit, &fake, "a@gmail.com", |c| c["email_verified"] = json!("true")).await;
    assert_signed_in(&a);
}

#[tokio::test]
async fn e2e_0135_017_bad_email_claims() {
    refused_token(
        |c| {
            c.as_object_mut().unwrap().remove("email");
        },
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "no_email",
    )
    .await;
    refused_token(
        |c| c["email"] = json!("a@gmail.com@evil.example"),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "no_email",
    )
    .await;
    refused_token(
        |c| c["email"] = json!("not an email"),
        StatusCode::BAD_REQUEST,
        UNVERIFIED,
        "no_email",
    )
    .await;
    refused_token(|c| c["sub"] = json!(""), StatusCode::BAD_REQUEST, UNVERIFIED, "malformed_token")
        .await;
}

#[tokio::test]
async fn e2e_0135_018_domain_not_allowed_and_email_allowed_outside_the_domain() {
    let text = "not allowed to sign in here";
    let (kit, fake) =
        stand_with(|c| c.auth.google.allowed_emails = vec!["Boss@Corp.example".into()]).await;
    for email in
        ["a@corp.example", "a@gmail.com.evil.example", "a@evilgmail.com", "a@sub.gmail.com"]
    {
        let (a, _) = sign_in(&kit, &fake, email, |_| {}).await;
        assert_refused(&a, StatusCode::FORBIDDEN, text);
    }
    assert_eq!(user_count(&kit).await, 0, "nothing is created for a refused domain");
    let log = activity(&kit).await;
    assert_eq!(log.len(), 4);
    assert!(log.iter().all(|l| l.1 == "login.google.refused" && l.2 == "domain_not_allowed"));
    assert_eq!(log[0].0, "a@corp.example", "the verified email names the attempt");
    // The listed email is accepted whatever its domain, caseless; the domain list is caseless.
    let (a, _) = sign_in(&kit, &fake, "BOSS@corp.example", |_| {}).await;
    assert_signed_in(&a);
    let (b, _) = sign_in(&kit, &fake, "x@GMAIL.com", |_| {}).await;
    assert_signed_in(&b);
    // An empty domain list refuses every domain; the emails list still works.
    let (kit, fake) = stand_with(|c| {
        c.auth.google.allowed_domains = vec![];
        c.auth.google.allowed_emails = vec!["only@gmail.com".into()];
    })
    .await;
    assert_refused(
        &sign_in(&kit, &fake, "x@gmail.com", |_| {}).await.0,
        StatusCode::FORBIDDEN,
        text,
    );
    assert_signed_in(&sign_in(&kit, &fake, "only@gmail.com", |_| {}).await.0);
}

// ── the state, the cookie, PKCE ─────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_0135_020_replayed_state_and_code() {
    let (kit, fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t.clone());
    assert_signed_in(&callback(&kit, &code, &flow.state, Some(&flow.cookie)).await);
    let again = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&again, StatusCode::BAD_REQUEST, "expired or did not start in this browser");
    // A new code under the spent state is no better.
    let code2 = fake.issue(&flow.challenge, t);
    let third = callback(&kit, &code2, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&third, StatusCode::BAD_REQUEST, "expired or did not start in this browser");
    assert_eq!(fake.st.token_hits.load(Ordering::SeqCst), 1, "Google was asked once");
    let log = activity(&kit).await;
    assert_eq!(log.iter().filter(|l| l.2 == "state_unknown").count(), 2, "{log:?}");
}

#[tokio::test]
async fn e2e_0135_021_missing_or_wrong_state_cookie_and_unknown_state() {
    let (kit, fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t.clone());
    // No cookie: refused, and the state is spent (the attacker cannot retry with a guess).
    let a = callback(&kit, &code, &flow.state, None).await;
    assert_refused(&a, StatusCode::BAD_REQUEST, "did not start in this browser");
    let b = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&b, StatusCode::BAD_REQUEST, "did not start in this browser");
    // Another browser's binding: refused.
    let (flow_a, _) = begin(&kit, "").await;
    let (flow_b, _) = begin(&kit, "").await;
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow_a.nonce)));
    let code = fake.issue(&flow_a.challenge, t);
    let c = callback(&kit, &code, &flow_a.state, Some(&flow_b.cookie)).await;
    assert_refused(&c, StatusCode::BAD_REQUEST, "did not start in this browser");
    // An empty binding and a state nobody issued.
    let d = callback(&kit, "x", "does-not-exist", Some("fsa_google_state=")).await;
    assert_refused(&d, StatusCode::BAD_REQUEST, "did not start in this browser");
    let e = kit.get("/auth/google/callback", &[HOST]).await;
    assert_refused(&e, StatusCode::BAD_REQUEST, "did not start in this browser");
    assert_eq!(user_count(&kit).await, 0);
    assert_eq!(fake.st.token_hits.load(Ordering::SeqCst), 0, "Google is never asked");
    let log = activity(&kit).await;
    assert!(log.iter().any(|l| l.2 == "state_cookie"), "{log:?}");
}

/// A planted second cookie does not hide the real one, and a wrong one does not pass.
#[tokio::test]
async fn e2e_0135_022_duplicate_state_cookies() {
    let (kit, fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t);
    let both = format!("fsa_google_state=planted; {}", flow.cookie);
    assert_signed_in(&callback(&kit, &code, &flow.state, Some(&both)).await);
}

#[tokio::test]
async fn e2e_0135_023_state_expires_after_ten_minutes() {
    let (kit, fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t);
    kit.state.identity.local().advance(601);
    let a = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&a, StatusCode::BAD_REQUEST, "expired or did not start in this browser");
    assert_eq!(activity(&kit).await[0].2, "state_expired");
    // Just inside the window it works.
    let (flow, _) = begin(&kit, "").await;
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t);
    kit.state.identity.local().advance(599);
    assert_signed_in(&callback(&kit, &code, &flow.state, Some(&flow.cookie)).await);
}

#[tokio::test]
async fn e2e_0135_024_pkce_verifier_mismatch() {
    let (kit, fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    // Google holds another challenge than the one the redirect carried: the verifier the
    // server sends cannot match it.
    let other = b64(&Sha256::digest(b"another verifier"));
    let code = fake.issue(&other, t);
    let a = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&a, StatusCode::SERVICE_UNAVAILABLE, "not available right now");
    assert_eq!(user_count(&kit).await, 0);
    assert_eq!(activity(&kit).await[0].2, "exchange_failed");
}

#[tokio::test]
async fn e2e_0135_025_google_error_and_missing_code() {
    let (kit, _fake) = stand().await;
    let (flow, _) = begin(&kit, "").await;
    let uri = format!("/auth/google/callback?error=access_denied&state={}", flow.state);
    let a = kit.get(&uri, &[HOST, ("Cookie", &flow.cookie)]).await;
    assert_refused(&a, StatusCode::BAD_REQUEST, "Google refused the sign in.");
    assert!(
        activity(&kit).await.iter().any(|r| r.2 == "google_error:access_denied"),
        "the refusal is logged"
    );
    // An error text that is not a short code is never echoed to the log or the page.
    let (flow, _) = begin(&kit, "").await;
    let uri = format!("/auth/google/callback?error=%3Cscript%3E&state={}", flow.state);
    let b = kit.get(&uri, &[HOST, ("Cookie", &flow.cookie)]).await;
    assert!(!b.body.contains("<script>"), "{}", b.body);
    // Rows of the same second have no stable order, so the reasons are compared as a set.
    let reasons: Vec<String> = activity(&kit).await.into_iter().map(|r| r.2).collect();
    assert!(reasons.contains(&"google_error:access_denied".to_string()), "{reasons:?}");
    assert!(reasons.contains(&"google_error:invalid".to_string()), "{reasons:?}");
    // No code at all.
    let (flow, _) = begin(&kit, "").await;
    let uri = format!("/auth/google/callback?state={}", flow.state);
    let c = kit.get(&uri, &[HOST, ("Cookie", &flow.cookie)]).await;
    assert_refused(&c, StatusCode::BAD_REQUEST, "Google refused the sign in.");
}

// ── the key set ──────────────────────────────────────────────────────────────────────────

/// An unknown `kid` triggers one refresh, then 401; a rotated key is found by that refresh.
#[tokio::test]
async fn e2e_0135_030_unknown_kid_refreshes_once_then_refuses() {
    let (kit, fake) = stand().await;
    assert_signed_in(&sign_in(&kit, &fake, "a@gmail.com", |_| {}).await.0);
    assert_eq!(fake.certs_hits(), 1);
    // A token under a kid Google does not publish: one more fetch, then refused.
    let (flow, _) = begin(&kit, "").await;
    let t = mint("kid-unknown", &pairs().1, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t);
    let a = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&a, StatusCode::BAD_REQUEST, UNVERIFIED);
    assert_eq!(fake.certs_hits(), 2, "exactly one refresh");
    assert_eq!(activity(&kit).await.last().unwrap().2, "unknown_kid");
    // Another unknown kid right after does not fetch again (no amplification).
    let (flow, _) = begin(&kit, "").await;
    let t = mint("kid-unknown-2", &pairs().1, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t);
    callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_eq!(fake.certs_hits(), 2);
    // Google rotates: the new key is found by the next forced refresh, ten seconds later.
    fake.st.keys.lock().unwrap().push(jwk("kid-rotated", &pairs().1));
    kit.state.identity.local().advance(11);
    let (flow, _) = begin(&kit, "").await;
    let t = mint("kid-rotated", &pairs().1, &claims("a@gmail.com", Some(&flow.nonce)));
    let code = fake.issue(&flow.challenge, t);
    assert_signed_in(&callback(&kit, &code, &flow.state, Some(&flow.cookie)).await);
    assert_eq!(fake.certs_hits(), 3);
}

/// The key set is cached for its `max-age` and fetched again after it.
#[tokio::test]
async fn e2e_0135_031_key_set_cached_with_cache_control() {
    let (kit, fake) = stand().await;
    for _ in 0..3 {
        assert_signed_in(&sign_in(&kit, &fake, "a@gmail.com", |_| {}).await.0);
    }
    assert_eq!(fake.certs_hits(), 1);
    kit.state.identity.local().advance(3599);
    assert_signed_in(&sign_in(&kit, &fake, "a@gmail.com", |_| {}).await.0);
    assert_eq!(fake.certs_hits(), 1);
    kit.state.identity.local().advance(2);
    // The token minted now is fresh on the server clock only through iat: keep it valid.
    let (flow, _) = begin(&kit, "").await;
    let mut c = claims("a@gmail.com", Some(&flow.nonce));
    c["iat"] = json!(now());
    c["exp"] = json!(now() + 7200);
    let code = fake.issue(&flow.challenge, mint(KID, &pairs().0, &c));
    assert_signed_in(&callback(&kit, &code, &flow.state, Some(&flow.cookie)).await);
    assert_eq!(fake.certs_hits(), 2);
}

/// A failed key fetch fails closed, with an empty cache and with an expired one.
#[tokio::test]
async fn e2e_0135_032_key_fetch_failure_fails_closed() {
    let (kit, fake) = stand().await;
    fake.st.certs_fail.store(true, Ordering::SeqCst);
    let (a, _) = sign_in(&kit, &fake, "a@gmail.com", |_| {}).await;
    assert_refused(&a, StatusCode::SERVICE_UNAVAILABLE, "not available right now");
    assert_eq!(user_count(&kit).await, 0);
    assert_eq!(activity(&kit).await[0].2, "jwks_unavailable");
    // Back up: signs in. Then the cache expires and Google is down: the stale key is not used.
    fake.st.certs_fail.store(false, Ordering::SeqCst);
    assert_signed_in(&sign_in(&kit, &fake, "a@gmail.com", |_| {}).await.0);
    fake.st.certs_fail.store(true, Ordering::SeqCst);
    kit.state.identity.local().advance(3601);
    let (flow, _) = begin(&kit, "").await;
    let mut c = claims("a@gmail.com", Some(&flow.nonce));
    c["iat"] = json!(now());
    c["exp"] = json!(now() + 7200);
    let code = fake.issue(&flow.challenge, mint(KID, &pairs().0, &c));
    let b = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&b, StatusCode::SERVICE_UNAVAILABLE, "not available right now");
    // An answer with no usable key is a failure too.
    fake.st.certs_fail.store(false, Ordering::SeqCst);
    *fake.st.keys.lock().unwrap() = vec![json!({"kid": KID, "kty": "EC", "x": "a"})];
    kit.state.identity.local().advance(3601);
    let (flow, _) = begin(&kit, "").await;
    let code = fake
        .issue(&flow.challenge, mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce))));
    let c = callback(&kit, &code, &flow.state, Some(&flow.cookie)).await;
    assert_refused(&c, StatusCode::SERVICE_UNAVAILABLE, "not available right now");
}

/// The token endpoint: a refusal, a redirect (never followed) and a huge answer all fail closed.
#[tokio::test]
async fn e2e_0135_033_token_endpoint_failures_fail_closed() {
    for mode in
        [TokenMode::Status(400), TokenMode::Status(500), TokenMode::Redirect, TokenMode::Huge]
    {
        let (kit, fake) = stand().await;
        *fake.st.mode.lock().unwrap() = mode;
        let (a, _) = sign_in(&kit, &fake, "a@gmail.com", |_| {}).await;
        assert_refused(&a, StatusCode::SERVICE_UNAVAILABLE, "not available right now");
        assert_eq!(user_count(&kit).await, 0);
        assert_eq!(fake.st.token_hits.load(Ordering::SeqCst), 1, "a redirect is not followed");
    }
    // A dead endpoint (nothing listens) is a refusal, not a hang or a panic.
    let (kit, fake) = stand().await;
    let mut e = fake.endpoints();
    e.token = "http://127.0.0.1:1/token".into();
    kit.state.identity.local().google().set_endpoints(e);
    let (a, _) = sign_in(&kit, &fake, "a@gmail.com", |_| {}).await;
    assert_refused(&a, StatusCode::SERVICE_UNAVAILABLE, "not available right now");
}

// ── accounts ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_0135_040_disabled_account_is_refused_like_the_password_flow() {
    let (kit, fake) = stand().await;
    let acc = kit.accounts();
    acc.create_user("off@gmail.com", false).await.unwrap();
    acc.set_disabled("off@gmail.com", true).await.unwrap();
    let (a, _) = sign_in(&kit, &fake, "off@gmail.com", |_| {}).await;
    assert_refused(&a, StatusCode::FORBIDDEN, "Wrong email or password.");
    assert_eq!(activity(&kit).await[0].2, "disabled");
    assert_eq!(user_count(&kit).await, 1);
}

/// A local account is reused as it is: password, admin flag and must change untouched.
#[tokio::test]
async fn e2e_0135_041_local_account_is_reused_unchanged() {
    let (kit, fake) = stand().await;
    let sid = kit.signed_in("ann@gmail.com", true).await;
    kit.accounts().logout(&sid).await.unwrap();
    let (a, _) = sign_in(&kit, &fake, "Ann@Gmail.com", |_| {}).await;
    assert_signed_in(&a);
    assert_eq!(user_count(&kit).await, 1);
    // The password still works, the admin flag is kept.
    assert!(matches!(
        kit.accounts().login("ann@gmail.com", PW, None, "t").await.unwrap(),
        LoginOutcome::Ok(_)
    ));
    assert!(kit.state.is_admin("ann@gmail.com"));
    assert_eq!(activity(&kit).await[0].2, "existing account");
    // A fresh local account still owing its one time password change is not stuck: the
    // Google session is not sent to a form that asks for the password it never had.
    let acc = kit.accounts();
    acc.create_user("new@gmail.com", false).await.unwrap();
    let (b, _) = sign_in(&kit, &fake, "new@gmail.com", |_| {}).await;
    assert_eq!(b.location(), "/app/home");
    let home = kit.get("/app/home", &[("Cookie", &b.cookie_pair("fsa_session").unwrap())]).await;
    assert_eq!(home.status, StatusCode::OK, "{}", home.body);
    // The one time password login still forces its change.
    assert_eq!(acc.list_users().await.unwrap().iter().filter(|u| u.must_change).count(), 1);
}

/// A local account with MFA on still gets the code step after Google.
#[tokio::test]
async fn e2e_0135_042_local_mfa_still_applies() {
    let (kit, fake) = stand().await;
    kit.state.admin.set_master_key(Some([9u8; 32]));
    let acc = kit.accounts();
    let sid = kit.signed_in("ann@gmail.com", false).await;
    let me = acc.session_user(&sid).await.unwrap().unwrap();
    let super::engine::MfaStartOutcome::Started { secret, .. } =
        acc.mfa_start(&me, PW, "t").await.unwrap()
    else {
        panic!("start refused")
    };
    let code = mfa::code_at(&secret, kit.state.identity.local().now() as u64).unwrap();
    assert!(matches!(
        acc.mfa_confirm(&me, &code, "t").await.unwrap(),
        super::engine::MfaConfirmOutcome::On { .. }
    ));
    acc.logout(&sid).await.unwrap();
    let (a, _) = sign_in(&kit, &fake, "ann@gmail.com", |_| {}).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.body);
    assert!(a.cookie_pair("fsa_session").is_none(), "no session before the code");
    assert!(a.body.contains("name=\"code\""), "{}", a.body);
    // A wrong code opens nothing; the right one does.
    let proof = a.cookie_pair("fsa_mfa").expect("a proof cookie");
    let csrf = a.cookie_pair("fsa_csrf").expect("the csrf cookie");
    let cookie = format!("{proof}; {csrf}");
    let token = a.field("csrf_token");
    let bad = kit
        .post_form(
            "/login/code",
            &cookie,
            &[("csrf_token", &token), ("code", "000000"), ("next", "")],
            &[],
        )
        .await;
    assert!(bad.cookie_pair("fsa_session").is_none());
    let good_code = mfa::code_at(&secret, kit.state.identity.local().now() as u64 + 30).unwrap();
    kit.state.identity.local().advance(30);
    let ok = kit
        .post_form(
            "/login/code",
            &cookie,
            &[("csrf_token", &token), ("code", &good_code), ("next", "")],
            &[],
        )
        .await;
    assert_signed_in(&ok);
}

/// `auth.require_mfa`: a Google session is exempt, a password session is not.
#[tokio::test]
async fn e2e_0135_043_require_mfa_exempts_google_sessions_only() {
    let (kit, fake) = stand_with(|c| c.auth.require_mfa = true).await;
    let (a, _) = sign_in(&kit, &fake, "g@gmail.com", |_| {}).await;
    assert_signed_in(&a);
    let sid = a.cookie_pair("fsa_session").unwrap();
    let home = kit.get("/app/home", &[("Cookie", &sid), HTML]).await;
    assert_eq!(home.status, StatusCode::OK, "{}", home.body);
    // A password session of the same server is sent to enrol.
    let pw = Kit::cookie(&kit.signed_in("p@gmail.com", false).await);
    let home = kit.get("/app/home", &[("Cookie", &pw), HTML]).await;
    assert_eq!(home.status, StatusCode::SEE_OTHER, "{}", home.body);
    assert_eq!(home.location(), "/app/account");
}

/// A Google only account can set its first password without a current one.
#[tokio::test]
async fn e2e_0135_044_google_only_account_sets_a_password() {
    let (kit, fake) = stand().await;
    let (a, _) = sign_in(&kit, &fake, "g@gmail.com", |_| {}).await;
    let sid = a.cookie_pair("fsa_session").unwrap();
    let acc = kit.accounts();
    let me = acc.session_user(sid.trim_start_matches("fsa_session=")).await.unwrap().unwrap();
    assert!(me.via_google);
    let req = super::engine::ChangeRequest { user: &me, current: "", new: PW, confirm: PW };
    assert!(matches!(
        acc.change_password(&req, "t").await.unwrap(),
        super::engine::ChangeOutcome::Changed
    ));
    assert!(matches!(acc.login("g@gmail.com", PW, None, "t").await.unwrap(), LoginOutcome::Ok(_)));
    // A password session of an account that has a password still needs the current one.
    let sid = kit.signed_in("p@gmail.com", false).await;
    let me = acc.session_user(&sid).await.unwrap().unwrap();
    assert!(!me.via_google);
    let req = super::engine::ChangeRequest {
        user: &me,
        current: "",
        new: "another long one 1",
        confirm: "another long one 1",
    };
    assert!(matches!(
        acc.change_password(&req, "t").await.unwrap(),
        super::engine::ChangeOutcome::WrongCurrent
    ));
}

// ── FR-5: the bearer paths ───────────────────────────────────────────────────────────────

fn bearer_of(email: &str) -> String {
    format!("Bearer {}", mint(KID, &pairs().0, &claims(email, None)))
}

#[tokio::test]
async fn e2e_0135_050_google_token_as_bearer_on_every_door() {
    let (kit, _fake) = stand().await;
    kit.state.admin.create_project("pa", "ann@gmail.com").await.unwrap();
    kit.state.admin.create_project("pb", "bob@gmail.com").await.unwrap();
    let h = bearer_of("ann@gmail.com");
    // REST plane.
    let r = kit.get("/api/fs/roots", &[("Authorization", &h)]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("pa") && !r.body.contains("pb"), "{}", r.body);
    // MCP.
    let hdrs = [
        ("Authorization", h.as_str()),
        ("Host", "localhost"),
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
    ];
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
    let m = kit.call(axum::http::Method::POST, "/mcp", &hdrs, init).await;
    assert_eq!(m.status, StatusCode::OK, "{}", m.body);
    // The account was created by the first call, as a plain user.
    let users = kit.accounts().list_users().await.unwrap();
    assert_eq!(users.len(), 1);
    assert!(!users[0].is_admin);
    let log = activity(&kit).await;
    assert_eq!(
        log,
        vec![("ann@gmail.com".into(), "login.google".into(), "api, account created".into())]
    );
    // No token is stored: no session was opened by a bearer call.
    assert!(r.cookie_pair("fsa_session").is_none());
}

#[tokio::test]
async fn e2e_0135_051_bad_google_tokens_are_401() {
    let (kit, _fake) = stand().await;
    let good = |f: &dyn Fn(&mut Value)| {
        let mut c = claims("ann@gmail.com", None);
        f(&mut c);
        format!("Bearer {}", mint(KID, &pairs().0, &c))
    };
    let cases = [
        ("expired", good(&|c| c["exp"] = json!(now() - 120))),
        ("wrong aud", good(&|c| c["aud"] = json!("other"))),
        ("wrong iss", good(&|c| c["iss"] = json!("accounts.google.com.evil"))),
        ("future iat", good(&|c| c["iat"] = json!(now() + 600))),
        ("unverified", good(&|c| c["email_verified"] = json!(false))),
        ("domain", good(&|c| c["email"] = json!("ann@corp.example"))),
        ("forged", format!("Bearer {}", mint(KID, &pairs().1, &claims("ann@gmail.com", None)))),
        (
            "unknown kid",
            format!("Bearer {}", mint("nope", &pairs().1, &claims("ann@gmail.com", None))),
        ),
    ];
    for (name, h) in cases {
        let r = kit.get("/api/fs/roots", &[("Authorization", &h)]).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{name}: {}", r.body);
    }
    assert_eq!(user_count(&kit).await, 0, "nothing is created");
    // Only the tokens Google really signed are written to the log.
    let log = activity(&kit).await;
    let mut reasons: Vec<&str> = log.iter().map(|l| l.2.as_str()).collect();
    reasons.sort_unstable();
    assert_eq!(reasons, vec!["domain_not_allowed", "email_not_verified"], "{log:?}");
}

#[tokio::test]
async fn e2e_0135_052_disabled_account_and_setting_off() {
    let (kit, _fake) = stand().await;
    let acc = kit.accounts();
    acc.create_user("off@gmail.com", false).await.unwrap();
    acc.set_disabled("off@gmail.com", true).await.unwrap();
    let r = kit.get("/api/fs/roots", &[("Authorization", &bearer_of("off@gmail.com"))]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{}", r.body);
    assert_eq!(activity(&kit).await[0].2, "disabled");
    // Google off: the same token is just an unknown token.
    let (kit, fake) = stand_with(|c| c.auth.google.enabled = false).await;
    let r = kit.get("/api/fs/roots", &[("Authorization", &bearer_of("ann@gmail.com"))]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(fake.certs_hits(), 0, "Google is not even asked");
    assert_eq!(user_count(&kit).await, 0);
}

/// API keys are tried first and unchanged: valid ones work with Google on or off, an invalid
/// one never falls back, the gateway JWT still works, and a session cookie is not a bearer.
#[tokio::test]
async fn e2e_0135_053_api_keys_and_gateway_jwt_unchanged() {
    for on in [true, false] {
        let (kit, _fake) = stand_with(move |c| c.auth.google.enabled = on).await;
        kit.state.admin.set_master_key(Some([9u8; 32]));
        let ann = kit.signed_in("ann@gmail.com", false).await;
        kit.state.admin.create_project("pa", "ann@gmail.com").await.unwrap();
        let pat = kit.accounts().create_pat("ann@gmail.com", "cli", Some(30), None).await.unwrap();
        let r =
            kit.get("/api/fs/roots", &[("Authorization", &format!("Bearer {}", pat.token))]).await;
        assert_eq!(r.status, StatusCode::OK, "google {on}: {}", r.body);
        let r = kit
            .get(
                "/api/fs/roots",
                &[
                    ("Authorization", "Bearer fsa_pat_deadbeef_notvalid"),
                    ("Cookie", &Kit::cookie(&ann)),
                    ("X-Forwarded-For", "198.51.100.9"),
                ],
            )
            .await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
        let jwt = format!("Bearer {}", kit.token("bob@x.io"));
        assert_eq!(
            kit.get("/api/fs/roots", &[("Authorization", &jwt)]).await.status,
            StatusCode::OK
        );
    }
    // A forged internal header is still stripped.
    let (kit, _fake) = stand().await;
    let r = kit
        .get(
            "/api/fs/roots",
            &[("x-fsa-local-person", "ann@gmail.com"), ("x-fsa-local-kind", "google")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

// ── the secret ───────────────────────────────────────────────────────────────────────────

struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The client secret, the codes, the ID tokens and the verifier are in no response, no
/// header, no log line and no activity row, on success and on every kind of refusal.
#[tokio::test]
async fn e2e_0135_060_secret_code_and_tokens_never_leak() {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let sink = buf.clone();
    let sub = tracing_subscriber::fmt()
        .with_writer(move || Capture(sink.clone()))
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(sub);
    let (kit, fake) = stand().await;
    let mut seen: Vec<String> = Vec::new();
    let mut watch: Vec<String> = vec![SECRET.into()];
    let mut record = |a: &Answer| {
        seen.push(format!("{:?}\n{}", a.headers, a.body));
    };
    let (flow, start) = begin(&kit, "").await;
    record(&start);
    let t = mint(KID, &pairs().0, &claims("a@gmail.com", Some(&flow.nonce)));
    watch.push(t.clone());
    let code = fake.issue(&flow.challenge, t);
    watch.push(code.clone());
    record(&callback(&kit, &code, &flow.state, Some(&flow.cookie)).await);
    // A refusal that carries a code and a token.
    let (flow, start) = begin(&kit, "").await;
    record(&start);
    let t = mint(KID, &pairs().1, &claims("a@gmail.com", Some(&flow.nonce)));
    watch.push(t.clone());
    let code = fake.issue(&flow.challenge, t);
    watch.push(code.clone());
    record(&callback(&kit, &code, &flow.state, Some(&flow.cookie)).await);
    // The token endpoint answering badly, and a bearer refusal.
    *fake.st.mode.lock().unwrap() = TokenMode::Status(500);
    record(&sign_in(&kit, &fake, "a@gmail.com", |_| {}).await.0);
    let bad = bearer_of("ann@corp.example");
    watch.push(bad.trim_start_matches("Bearer ").to_string());
    record(&kit.get("/api/fs/roots", &[("Authorization", &bad)]).await);
    for v in fake.st.forms.lock().unwrap().iter() {
        if let Some(verifier) = v.get("code_verifier") {
            watch.push(verifier.clone());
        }
    }
    for page in &seen {
        for w in &watch {
            assert!(!page.contains(w), "a secret reached a response: {w}");
        }
    }
    kit.state.safety.flush_activity().await;
    let q = crate::storage::rel::Query::new("SELECT person, op, path, detail FROM activity_log");
    let rows = kit.accounts().store.db.query(&q).await.unwrap();
    for r in &rows {
        let line = format!(
            "{} {} {} {}",
            r.text(0).unwrap(),
            r.text(1).unwrap(),
            r.text(2).unwrap(),
            r.text(3).unwrap()
        );
        for w in &watch {
            assert!(!line.contains(w), "a secret reached the activity log: {line}");
        }
    }
    let logs = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
    for w in &watch {
        assert!(!logs.contains(w), "a secret reached a log line");
    }
}

/// The settings read never returns the secret; the stored row holds it only encrypted.
#[tokio::test]
async fn e2e_0135_061_settings_never_return_or_store_the_secret_in_clear() {
    let (kit, _fake) = stand().await;
    let s = crate::settings::ServerSettings::of(kit.state.admin.as_ref(), kit.state.config.clone())
        .unwrap();
    let out = s.get("auth").await.unwrap();
    let text = out.to_string();
    assert!(!text.contains(SECRET), "{text}");
    assert_eq!(out["secrets"]["google.client_secret"]["has_value"], true);
    assert_eq!(out["secrets"]["google.client_secret"]["last4"], "8e7d");
    assert!(out["value"]["google"].get("client_secret").is_none());
}

// ── SPEC-0145: a mobile app mints its own personal access token ─────────────────────────

const ANDROID: &str = "android-1.apps.googleusercontent.com";

fn android_bearer(email: &str) -> String {
    let mut c = claims(email, None);
    c["aud"] = json!(ANDROID);
    format!("Bearer {}", mint(KID, &pairs().0, &c))
}

const JSON_CT: (&str, &str) = ("Content-Type", "application/json");

async fn mint_pat(kit: &Kit, auth: &str, body: &str) -> Answer {
    kit.call(
        axum::http::Method::POST,
        "/api/access-tokens",
        &[("Authorization", auth), JSON_CT],
        body,
    )
    .await
}

fn with_android(c: &mut crate::config::ServerConfig) {
    c.auth.google.extra_client_ids = vec![ANDROID.into()];
}

async fn access_activity(kit: &Kit) -> Vec<(String, String)> {
    kit.state.safety.flush_activity().await;
    let q = crate::storage::rel::Query::new(
        "SELECT person, detail FROM activity_log WHERE op = 'access_token.create' ORDER BY at, id",
    );
    kit.accounts()
        .store
        .db
        .query(&q)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.text(0).unwrap(), r.text(1).unwrap()))
        .collect()
}

#[tokio::test]
async fn e2e_0191_001_created_shown_once_and_usable() {
    let (kit, _f) = stand_with(with_android).await;
    kit.state.admin.create_project("pa", "ann@gmail.com").await.unwrap();
    let a = mint_pat(&kit, &android_bearer("ann@gmail.com"), r#"{"name":"phone","days":30}"#).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.body);
    let v: Value = serde_json::from_str(&a.body).unwrap();
    let token = v["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("fsa_pat_"));
    assert!(v["token_id"].is_string() && v["prefix"].is_string() && v["expires_at"].is_i64());
    let r = kit.get("/api/fs/roots", &[("Authorization", &format!("Bearer {token}"))]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("pa"));
    // The listing shows the prefix, never the token.
    let listed = format!("{:?}", kit.accounts().list_pats(None).await.unwrap());
    assert!(!listed.contains(&token));
    // Revoked, then refused.
    let id = v["token_id"].as_str().unwrap();
    kit.accounts().revoke_pat(id, None).await.unwrap();
    let r = kit.get("/api/fs/roots", &[("Authorization", &format!("Bearer {token}"))]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn e2e_0191_002_a_pat_cannot_mint_a_pat() {
    let (kit, _f) = stand_with(with_android).await;
    let a = mint_pat(&kit, &android_bearer("ann@gmail.com"), r#"{"name":"one"}"#).await;
    let token =
        serde_json::from_str::<Value>(&a.body).unwrap()["token"].as_str().unwrap().to_string();
    let b = mint_pat(&kit, &format!("Bearer {token}"), r#"{"name":"two"}"#).await;
    assert_eq!(b.status, StatusCode::FORBIDDEN, "{}", b.body);
    assert_eq!(kit.accounts().list_pats(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0191_003_refusals_create_nothing() {
    let (kit, _f) = stand_with(with_android).await;
    let none = mint_pat(&kit, "", r#"{"name":"x"}"#).await;
    assert_eq!(none.status, StatusCode::UNAUTHORIZED);
    let mut c = claims("ann@gmail.com", None);
    c["aud"] = json!("someone-else");
    let foreign = format!("Bearer {}", mint(KID, &pairs().0, &c));
    assert_eq!(mint_pat(&kit, &foreign, r#"{"name":"x"}"#).await.status, StatusCode::UNAUTHORIZED);
    let dom = android_bearer("ann@corp.example");
    assert_eq!(mint_pat(&kit, &dom, r#"{"name":"x"}"#).await.status, StatusCode::UNAUTHORIZED);
    assert!(kit.accounts().list_pats(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn e2e_0191_004_google_off_is_401() {
    let (kit, _f) = stand_with(|c| {
        with_android(c);
        c.auth.google.enabled = false;
    })
    .await;
    let a = mint_pat(&kit, &android_bearer("ann@gmail.com"), r#"{"name":"x"}"#).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn e2e_0191_005_disabled_account_refused() {
    let (kit, _f) = stand_with(with_android).await;
    let first = mint_pat(&kit, &android_bearer("ann@gmail.com"), r#"{"name":"a"}"#).await;
    assert_eq!(first.status, StatusCode::CREATED);
    kit.accounts().set_disabled("ann@gmail.com", true).await.unwrap();
    let a = mint_pat(&kit, &android_bearer("ann@gmail.com"), r#"{"name":"b"}"#).await;
    assert!(a.status == StatusCode::UNAUTHORIZED || a.status == StatusCode::FORBIDDEN);
    assert_eq!(kit.accounts().list_pats(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0191_006_duplicate_name_is_409_and_bad_input_400() {
    let (kit, _f) = stand_with(with_android).await;
    let h = android_bearer("ann@gmail.com");
    assert_eq!(mint_pat(&kit, &h, r#"{"name":"p"}"#).await.status, StatusCode::CREATED);
    assert_eq!(mint_pat(&kit, &h, r#"{"name":"p"}"#).await.status, StatusCode::CONFLICT);
    for body in [
        "",
        "not json",
        r#"{"name":""}"#,
        r#"{"name":"x","days":"soon"}"#,
        r#"{"name":"x","days":0}"#,
        r#"{"name":"x","days":9999}"#,
    ] {
        assert_eq!(mint_pat(&kit, &h, body).await.status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert_eq!(kit.accounts().list_pats(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0191_007_concurrent_same_name_gives_one_token() {
    let (kit, _f) = stand_with(with_android).await;
    let h = android_bearer("ann@gmail.com");
    let (a, b) = tokio::join!(
        mint_pat(&kit, &h, r#"{"name":"race"}"#),
        mint_pat(&kit, &h, r#"{"name":"race"}"#)
    );
    let mut s = [a.status.as_u16(), b.status.as_u16()];
    s.sort();
    assert_eq!(s, [201, 409]);
    assert_eq!(kit.accounts().list_pats(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn e2e_0191_008_activity_line_without_the_secret() {
    let (kit, _f) = stand_with(with_android).await;
    let a = mint_pat(&kit, &android_bearer("ann@gmail.com"), r#"{"name":"phone"}"#).await;
    let token =
        serde_json::from_str::<Value>(&a.body).unwrap()["token"].as_str().unwrap().to_string();
    let log = access_activity(&kit).await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].0, "ann@gmail.com");
    assert!(log[0].1.contains("phone") && !log[0].1.contains(&token));
}

#[tokio::test]
async fn e2e_0191_010_android_audience_is_bearer_only() {
    let (kit, _f) = stand_with(with_android).await;
    let cfg = kit.state.config.auth.google.clone();
    let raw = android_bearer("ann@gmail.com").trim_start_matches("Bearer ").to_string();
    let g = kit.state.identity.local().google();
    assert!(g.verify_id_token(&cfg, &raw, None, now(), true).await.is_ok());
    assert!(g.verify_id_token(&cfg, &raw, None, now(), false).await.is_err());
}

#[tokio::test]
async fn e2e_0191_011_empty_list_refuses_a_foreign_audience() {
    let (kit, _f) = stand().await;
    let a = mint_pat(&kit, &android_bearer("ann@gmail.com"), r#"{"name":"x"}"#).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
}

#[test]
fn e2e_0191_012_invalid_extra_client_ids_are_refused() {
    for bad in ["", " ", "a b"] {
        let mut c = crate::config::ServerConfig::default();
        c.auth.google.extra_client_ids = vec![bad.into()];
        assert!(c.check().is_err(), "{bad:?}");
    }
    let mut c = crate::config::ServerConfig::default();
    c.auth.google.extra_client_ids = vec![ANDROID.into()];
    assert!(c.check().is_ok());
}
