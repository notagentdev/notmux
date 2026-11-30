use base64::Engine as _;
use parking_lot::Mutex;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// Token time-to-live in seconds (14 days).
pub const TOKEN_TTL_SECS: u64 = 14 * 24 * 3600;

/// A stored token record.
#[allow(dead_code)]
pub struct TokenRecord {
    pub id: String,
    pub token_hmac: Vec<u8>,
    pub created_at: SystemTime,
    pub last_used_at: Mutex<SystemTime>,
    pub name: Option<String>,
}

/// Rate limiter state for pairing attempts.
struct RateLimiter {
    /// Per-IP attempt timestamps (IP -> list of attempt times)
    per_ip: HashMap<IpAddr, Vec<Instant>>,
    /// Global attempt timestamps
    global: Vec<Instant>,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            per_ip: HashMap::new(),
            global: Vec::new(),
        }
    }

    /// Check if a pairing attempt from this IP should be rate-limited.
    /// Returns Ok(()) if allowed, Err(()) if rate-limited.
    fn check(&mut self, ip: IpAddr) -> Result<(), ()> {
        let now = Instant::now();
        let window = Duration::from_secs(60);

        // Prune old entries
        self.global.retain(|t| now.duration_since(*t) < window);

        // Prune all per-IP entries and remove IPs with no recent attempts
        self.per_ip.retain(|_, attempts| {
            attempts.retain(|t| now.duration_since(*t) < window);
            !attempts.is_empty()
        });

        let ip_attempts = self.per_ip.entry(ip).or_default();

        // Check global limit: 30/min
        if self.global.len() >= 30 {
            return Err(());
        }

        // Check per-IP limit: 5/min
        if ip_attempts.len() >= 5 {
            return Err(());
        }

        // Record attempt
        self.global.push(now);
        ip_attempts.push(now);

        Ok(())
    }
}

/// Manages pairing codes, token validation, and rate limiting.
pub struct AuthStore {
    inner: Mutex<AuthStoreInner>,
    tokens_path: PathBuf,
    pair_code_path: PathBuf,
}

struct AuthStoreInner {
    /// HMAC key (app secret), 32 bytes
    app_secret: Vec<u8>,
    /// Current pairing code (base32, 8 chars with dash e.g. "K7M2-9QFP")
    current_code: Option<String>,
    /// When the current code was generated
    code_created_at: Instant,
    /// Stored token records (HMAC digests only)
    tokens: Vec<TokenRecord>,
    /// Rate limiter for pairing
    rate_limiter: RateLimiter,
}

impl AuthStore {
    /// Create a new AuthStore, loading or generating the app secret.
    /// Previously issued tokens are loaded from disk so clients survive restarts.
    pub fn new() -> Self {
        let app_secret = load_or_create_secret();
        let t_path = tokens_path();
        let tokens = load_tokens_from(&t_path);

        Self {
            inner: Mutex::new(AuthStoreInner {
                app_secret,
                current_code: None,
                code_created_at: Instant::now(),
                tokens,
                rate_limiter: RateLimiter::new(),
            }),
            tokens_path: t_path,
            pair_code_path: pair_code_path(),
        }
    }

    /// Create an AuthStore with a given secret and isolated temp directory (for testing).
    #[cfg(test)]
    fn with_secret(secret: Vec<u8>) -> Self {
        let test_dir = std::env::temp_dir().join(format!(
            "notmux-auth-test-{:?}-{}",
            std::thread::current().id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&test_dir).expect("create test temp dir");
        Self {
            inner: Mutex::new(AuthStoreInner {
                app_secret: secret,
                current_code: None,
                code_created_at: Instant::now(),
                tokens: Vec::new(),
                rate_limiter: RateLimiter::new(),
            }),
            tokens_path: test_dir.join("remote_tokens.json"),
            pair_code_path: test_dir.join("pair_code"),
        }
    }

    /// Generate a new pairing code (or return the current one if still valid).
    /// Code format: "XXXX-XXXX" using base32 chars, 60s TTL.
    pub fn get_or_create_code(&self) -> String {
        let mut inner = self.inner.lock();
        let now = Instant::now();

        // Return existing code if still valid (60s TTL)
        if let Some(ref code) = inner.current_code
            && now.duration_since(inner.code_created_at) < Duration::from_secs(60)
        {
            return code.clone();
        }

        // Generate new code
        let code = generate_pairing_code();
        inner.current_code = Some(code.clone());
        inner.code_created_at = now;
        code
    }

    /// Generate a fresh pairing code unconditionally (for explicit pairing dialog).
    pub fn generate_fresh_code(&self) -> String {
        let mut inner = self.inner.lock();
        let code = generate_pairing_code();
        inner.current_code = Some(code.clone());
        inner.code_created_at = Instant::now();
        code
    }

    /// Invalidate the current pairing code (called when pairing dialog closes).
    pub fn invalidate_code(&self) {
        let mut inner = self.inner.lock();
        inner.current_code = None;
    }

    /// Returns seconds remaining for the current code, or 0 if no code/expired.
    pub fn code_remaining_secs(&self) -> u64 {
        let inner = self.inner.lock();
        match &inner.current_code {
            Some(_) => {
                let elapsed = Instant::now()
                    .duration_since(inner.code_created_at)
                    .as_secs();
                60u64.saturating_sub(elapsed)
            }
            None => 0,
        }
    }

    /// Attempt to pair with a code. Returns a bearer token on success.
    pub fn try_pair(&self, code: &str, ip: IpAddr) -> Result<String, PairError> {
        let mut inner = self.inner.lock();

        // Rate limit check
        if inner.rate_limiter.check(ip).is_err() {
            return Err(PairError::RateLimited);
        }

        // Validate code — try in-memory first, then file-based fallback
        let in_memory_valid = match &inner.current_code {
            Some(current) => {
                let now = Instant::now();
                let not_expired =
                    now.duration_since(inner.code_created_at) < Duration::from_secs(60);
                not_expired && constant_time_eq(current.as_bytes(), code.as_bytes())
            }
            None => false,
        };

        let file_valid = if !in_memory_valid {
            check_file_pair_code(code, &self.pair_code_path)
        } else {
            false
        };

        if !in_memory_valid && !file_valid {
            return Err(PairError::InvalidCode);
        }

        // Generate token (32 random bytes, base64url encoded)
        let mut token_bytes = [0u8; 32];
        rand::thread_rng().fill(&mut token_bytes);
        let token = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            token_bytes,
        );

        // Store HMAC of the token
        let token_hmac = compute_hmac(&inner.app_secret, token.as_bytes());
        let now = SystemTime::now();
        let record = TokenRecord {
            id: uuid::Uuid::new_v4().to_string(),
            token_hmac,
            created_at: now,
            last_used_at: Mutex::new(now),
            name: None,
        };
        inner.tokens.push(record);

        // Evict oldest tokens if we exceed the limit
        const MAX_TOKENS: usize = 64;
        let count = inner.tokens.len();
        if count > MAX_TOKENS {
            inner.tokens.drain(0..count - MAX_TOKENS);
        }

        // Invalidate the code that was used
        if in_memory_valid {
            inner.current_code = None;
        }
        if file_valid {
            let _ = std::fs::remove_file(&self.pair_code_path);
        }

        // Serialize under the lock (cheap), write after releasing it — the
        // file write must not block concurrent validations/pairings.
        let json = serialize_tokens(&inner.tokens);
        drop(inner);
        if let Some(json) = json {
            write_tokens_file(&self.tokens_path, &json);
        }

        Ok(token)
    }

    /// Validate the owner's local CLI proof, independent of remote-token TTL
    /// and eviction. The HTTP middleware must also require a loopback peer.
    pub fn validate_local_cli_token(&self, token: &str) -> bool {
        let inner = self.inner.lock();
        let expected = local_cli_token(&inner.app_secret);
        constant_time_eq(expected.as_bytes(), token.as_bytes())
    }

    /// Validate a remote bearer token. Returns true if valid and not expired.
    pub fn validate_token(&self, token: &str) -> bool {
        let inner = self.inner.lock();
        let candidate_hmac = compute_hmac(&inner.app_secret, token.as_bytes());
        let now = SystemTime::now();

        for record in &inner.tokens {
            if constant_time_eq(&record.token_hmac, &candidate_hmac) {
                // Remote credentials still expire; local CLI proof is separate.
                let age = now
                    .duration_since(record.created_at)
                    .unwrap_or(Duration::MAX);
                if age >= Duration::from_secs(TOKEN_TTL_SECS) {
                    return false;
                }
                *record.last_used_at.lock() = now;
                return true;
            }
        }
        false
    }

    /// List all non-expired tokens with metadata.
    pub fn list_tokens(&self) -> Vec<TokenInfo> {
        let inner = self.inner.lock();
        let now = SystemTime::now();
        inner
            .tokens
            .iter()
            .filter_map(|record| {
                let age = now
                    .duration_since(record.created_at)
                    .unwrap_or(Duration::MAX);
                if age >= Duration::from_secs(TOKEN_TTL_SECS) {
                    return None;
                }
                let created_unix = record
                    .created_at
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let last_used_unix = record
                    .last_used_at
                    .lock()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let expires_at = created_unix + TOKEN_TTL_SECS;
                Some(TokenInfo {
                    id: record.id.clone(),
                    created_at: created_unix,
                    last_used_at: last_used_unix,
                    expires_at,
                    name: record.name.clone(),
                })
            })
            .collect()
    }

    /// Revoke a token by ID. Returns true if the token was found and removed.
    pub fn revoke_token(&self, id: &str) -> bool {
        let mut inner = self.inner.lock();
        let before = inner.tokens.len();
        inner.tokens.retain(|r| r.id != id);
        let removed = inner.tokens.len() < before;
        let json = if removed {
            serialize_tokens(&inner.tokens)
        } else {
            None
        };
        drop(inner);
        if let Some(json) = json {
            write_tokens_file(&self.tokens_path, &json);
        }
        removed
    }

    /// Reload tokens from disk, replacing the in-memory token list.
    /// Local CLI authentication does not use or modify this registry.
    pub fn reload_tokens(&self) {
        let tokens = load_tokens_from(&self.tokens_path);
        let mut inner = self.inner.lock();
        inner.tokens = tokens;
    }

    /// Refresh a valid token: validate the current token, generate a new one,
    /// and keep both valid until their respective expiry times.
    pub fn refresh_token(&self, current_token: &str) -> Result<String, &'static str> {
        let mut inner = self.inner.lock();
        let candidate_hmac = compute_hmac(&inner.app_secret, current_token.as_bytes());
        let now = SystemTime::now();

        // Validate the current token
        let valid = inner.tokens.iter().any(|record| {
            constant_time_eq(&record.token_hmac, &candidate_hmac)
                && now
                    .duration_since(record.created_at)
                    .unwrap_or(Duration::MAX)
                    < Duration::from_secs(TOKEN_TTL_SECS)
        });
        if !valid {
            return Err("invalid or expired token");
        }

        // Generate a new token
        let mut token_bytes = [0u8; 32];
        rand::thread_rng().fill(&mut token_bytes);
        let new_token = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            token_bytes,
        );

        // Store HMAC of the new token (old token remains valid until its own expiry)
        let new_hmac = compute_hmac(&inner.app_secret, new_token.as_bytes());
        inner.tokens.push(TokenRecord {
            id: uuid::Uuid::new_v4().to_string(),
            token_hmac: new_hmac,
            created_at: now,
            last_used_at: Mutex::new(now),
            name: None,
        });

        // Evict oldest tokens if we exceed the limit
        const MAX_TOKENS: usize = 64;
        let count = inner.tokens.len();
        if count > MAX_TOKENS {
            inner.tokens.drain(0..count - MAX_TOKENS);
        }

        let json = serialize_tokens(&inner.tokens);
        drop(inner);
        if let Some(json) = json {
            write_tokens_file(&self.tokens_path, &json);
        }

        Ok(new_token)
    }
}

/// Information about a stored token, safe to expose to clients.
#[derive(Serialize, Clone)]
pub struct TokenInfo {
    pub id: String,
    pub created_at: u64,
    pub last_used_at: u64,
    pub expires_at: u64,
    pub name: Option<String>,
}

/// Pairing errors.
#[derive(Debug)]
pub enum PairError {
    InvalidCode,
    RateLimited,
}

/// Check a pairing code against the file-based code written by `notmux pair` CLI.
/// Returns true if the file exists, was modified within 60s, and the code matches.
fn check_file_pair_code(code: &str, path: &std::path::Path) -> bool {
    let metadata = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };

    // Check mtime is within 60s
    let modified = match metadata.modified() {
        Ok(t) => t,
        Err(_) => return false,
    };
    let age = std::time::SystemTime::now()
        .duration_since(modified)
        .unwrap_or(Duration::from_secs(u64::MAX));
    if age > Duration::from_secs(60) {
        return false;
    }

    let file_code = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return false,
    };

    constant_time_eq(file_code.trim().as_bytes(), code.as_bytes())
}

pub use notmux_cli::local_auth::{
    compute_hmac, generate_pairing_code, local_cli_token, pair_code_path, secret_path,
};

/// Constant-time comparison using the `subtle` crate.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    if a.len() != b.len() {
        return false;
    }
    a.ct_eq(b).into()
}

/// Load existing app secret or generate a new one.
fn load_or_create_secret() -> Vec<u8> {
    let path = secret_path();

    // Try to load existing secret
    if let Ok(data) = std::fs::read(&path) {
        if data.len() == 32 {
            return data;
        }
        log::warn!("Invalid remote_secret file (wrong size), regenerating");
    }

    // Generate new secret
    let mut secret = vec![0u8; 32];
    rand::thread_rng().fill(&mut secret[..]);

    // Persist it
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&path, &secret) {
        log::error!("Failed to write remote_secret: {}", e);
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            if let Err(e) = std::fs::set_permissions(&path, perms) {
                log::warn!("Failed to set remote_secret permissions: {}", e);
            }
        }
    }

    secret
}

/// Serializable representation of a token record for disk persistence.
#[derive(Serialize, Deserialize)]
pub struct PersistedToken {
    pub id: String,
    /// Base64-encoded HMAC digest.
    pub token_hmac: String,
    /// Unix timestamp (seconds since epoch).
    pub created_at: u64,
}

/// Path to the persisted tokens file.
pub fn tokens_path() -> PathBuf {
    crate::workspace::persistence::config_dir().join("remote_tokens.json")
}

/// Save token records to disk, filtering out expired tokens — serialize +
/// write in one call. Production code uses `serialize_tokens` +
/// `write_tokens_file` instead: only the (cheap) serialization belongs under
/// the auth mutex, the file write must happen after releasing it or slow
/// disk I/O blocks every concurrent token validation and pairing request.
#[cfg(test)]
fn save_tokens_to(path: &std::path::Path, tokens: &[TokenRecord]) {
    if let Some(json) = serialize_tokens(tokens) {
        write_tokens_file(path, &json);
    }
}

/// Serialize the non-expired tokens to pretty JSON (no filesystem access).
fn serialize_tokens(tokens: &[TokenRecord]) -> Option<String> {
    let now = SystemTime::now();
    let persisted: Vec<PersistedToken> = tokens
        .iter()
        .filter(|t| {
            now.duration_since(t.created_at).unwrap_or(Duration::MAX)
                < Duration::from_secs(TOKEN_TTL_SECS)
        })
        .map(|t| {
            let unix = t
                .created_at
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            PersistedToken {
                id: t.id.clone(),
                token_hmac: base64::engine::general_purpose::STANDARD.encode(&t.token_hmac),
                created_at: unix,
            }
        })
        .collect();

    match serde_json::to_string_pretty(&persisted) {
        Ok(j) => Some(j),
        Err(e) => {
            log::error!("Failed to serialize tokens: {}", e);
            None
        }
    }
}

/// Write the serialized token file (filesystem I/O — call without holding
/// the auth mutex).
fn write_tokens_file(path: &std::path::Path, json: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(path, json.as_bytes()) {
        log::error!("Failed to write remote_tokens.json: {}", e);
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Load token records from disk, filtering out expired tokens.
fn load_tokens_from(path: &std::path::Path) -> Vec<TokenRecord> {
    let data = match std::fs::read_to_string(path) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };

    let persisted: Vec<PersistedToken> = match serde_json::from_str(&data) {
        Ok(p) => p,
        Err(e) => {
            log::warn!("Failed to parse remote_tokens.json: {}", e);
            return Vec::new();
        }
    };

    let now = SystemTime::now();
    persisted
        .into_iter()
        .filter_map(|p| {
            let hmac_bytes = base64::engine::general_purpose::STANDARD
                .decode(&p.token_hmac)
                .ok()?;
            let created_at = SystemTime::UNIX_EPOCH + Duration::from_secs(p.created_at);
            // Filter out expired tokens
            let age = now.duration_since(created_at).unwrap_or(Duration::MAX);
            if age >= Duration::from_secs(TOKEN_TTL_SECS) {
                return None;
            }
            Some(TokenRecord {
                id: p.id,
                token_hmac: hmac_bytes,
                created_at,
                last_used_at: Mutex::new(now),
                name: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{bridge, pty_broadcaster::PtyBroadcaster, routes};
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::{Arc, RwLock, atomic::{AtomicBool, AtomicU64, Ordering}};

    fn test_router(store: Arc<AuthStore>, bridge_tx: bridge::BridgeSender) -> axum::Router {
        routes::build_router(
            bridge_tx,
            store,
            Arc::new(PtyBroadcaster::new()),
            Arc::new(tokio::sync::watch::channel(0).0),
            Instant::now(),
            Arc::new(tokio::sync::watch::channel(HashMap::new()).0),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::new(AtomicU64::new(0)),
        )
    }

    // Run the actual hook commands in a separate process so NOTMUX_CONFIG_DIR
    // never races other tests or touches the user's configuration.
    #[test]
    fn isolated_hook_command() {
        let Ok(command) = std::env::var("NOTMUX_TEST_HOOK_COMMAND") else {
            return;
        };
        assert!(std::env::var_os("NOTMUX_CONFIG_DIR").is_some());
        let args: &[&str] = match command.as_str() {
            "working" => &["agent-status", "working", "--terminal", "hook-test"],
            "stop" => &[
                "notify", "--title", "Claude Code", "--body", "Turn complete", "--terminal-id", "hook-test",
            ],
            other => panic!("unexpected hook command: {other}"),
        };
        let args: Vec<String> = std::iter::once("notmux").chain(args.iter().copied()).map(String::from).collect();
        let status = notmux_cli::run_args(&args);
        let expected = i32::from(std::env::var("NOTMUX_TEST_EXPECT_FAILURE").as_deref() == Ok("1"));
        assert_eq!(status, expected, "unexpected hook result");
    }

    async fn run_hook(directory: PathBuf, command: &'static str, expect_failure: bool) {
        let output = tokio::task::spawn_blocking(move || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "remote::auth::tests::isolated_hook_command", "--nocapture"])
                .env("NOTMUX_CONFIG_DIR", directory)
                .env("NOTMUX_TEST_HOOK_COMMAND", command)
                .env("NOTMUX_TEST_EXPECT_FAILURE", if expect_failure { "1" } else { "0" })
                .env("HTTP_PROXY", "http://127.0.0.1:1")
                .env("http_proxy", "http://127.0.0.1:1")
                .env("ALL_PROXY", "http://127.0.0.1:1")
                .env("all_proxy", "http://127.0.0.1:1")
                .env_remove("NO_PROXY")
                .env_remove("no_proxy")
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            output.status.success(),
            "{command} hook failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        // A filter that matches nothing would pass without running the hook.
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{command}: the isolated hook test did not run:\n{}",
            String::from_utf8_lossy(&output.stdout),
        );
    }

    fn test_store() -> AuthStore {
        AuthStore::with_secret(vec![42u8; 32])
    }

    fn test_ip() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    #[tokio::test]
    async fn local_cli_hooks_do_not_register_or_replace_expired_credentials() {
        let store = Arc::new(test_store());
        let directory = store.tokens_path.parent().unwrap().to_path_buf();
        std::fs::write(directory.join("remote_secret"), [42u8; 32]).unwrap();
        let old_cli = r#"{"token":"expired-cli-token","token_id":"expired","registered_at":1}"#;
        let old_tokens = serde_json::to_string(&vec![PersistedToken {
            id: "expired".into(),
            token_hmac: base64::engine::general_purpose::STANDARD
                .encode(compute_hmac(&[42u8; 32], b"expired-cli-token")),
            created_at: 1,
        }]).unwrap();
        std::fs::write(directory.join("cli.json"), old_cli).unwrap();
        std::fs::write(&store.tokens_path, &old_tokens).unwrap();

        let (bridge_tx, bridge_rx) = bridge::bridge_channel();
        let received = Arc::new(Mutex::new(Vec::new()));
        let captured = received.clone();
        let bridge_task = tokio::spawn(async move {
            while let Ok(message) = bridge_rx.recv().await {
                if let bridge::RemoteCommand::Action(action) = message.command {
                    captured.lock().push(serde_json::to_value(action).unwrap());
                }
                if let Some(reply) = message.reply {
                    let _ = reply.send(bridge::CommandResult::Ok(None));
                }
            }
        });
        let fail_next = Arc::new(AtomicBool::new(false));
        let failures = fail_next.clone();
        let router = test_router(store.clone(), bridge_tx).layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let failures = failures.clone();
                async move {
                    if failures.swap(false, Ordering::SeqCst) {
                        return axum::response::IntoResponse::into_response(
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        );
                    }
                    next.run(request).await
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        std::fs::write(directory.join("remote.json"), serde_json::json!({
            "port": address.port(), "pid": std::process::id(),
        }).to_string()).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .await.unwrap();
        });

        for command in ["working", "stop"] {
            run_hook(directory.clone(), command, false).await;
        }
        assert_eq!(received.lock().len(), 2);
        assert_eq!(received.lock()[0]["action"], "set_agent_activity");
        assert_eq!(received.lock()[1]["action"], "notify");
        assert_eq!(std::fs::read_to_string(directory.join("cli.json")).unwrap(), old_cli);
        assert_eq!(std::fs::read_to_string(&store.tokens_path).unwrap(), old_tokens);
        assert!(store.list_tokens().is_empty());

        // A temporary server error must not poison later hooks or change credentials.
        fail_next.store(true, Ordering::SeqCst);
        run_hook(directory.clone(), "working", true).await;
        run_hook(directory.clone(), "stop", false).await;
        assert_eq!(received.lock().len(), 3);
        assert_eq!(std::fs::read_to_string(directory.join("cli.json")).unwrap(), old_cli);
        assert_eq!(std::fs::read_to_string(&store.tokens_path).unwrap(), old_tokens);

        // First-use and concurrent hooks must not create a shared CLI-token file.
        std::fs::remove_file(directory.join("cli.json")).unwrap();
        let mut hooks = Vec::new();
        for _ in 0..8 {
            hooks.push(tokio::spawn(run_hook(directory.clone(), "stop", false)));
        }
        for hook in hooks {
            hook.await.unwrap();
        }
        assert_eq!(received.lock().len(), 11);
        assert!(!directory.join("cli.json").exists());
        assert_eq!(std::fs::read_to_string(&store.tokens_path).unwrap(), old_tokens);
        assert!(store.list_tokens().is_empty());
        server.abort();
        bridge_task.abort();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn local_cli_proof_survives_remote_expiry_eviction_and_restart() {
        let store = test_store();
        let local = local_cli_token(&[42u8; 32]);
        assert!(store.validate_local_cli_token(&local));
        assert!(!store.validate_token(&local), "not a remote/WebSocket credential");
        assert!(store.refresh_token(&local).is_err());
        assert!(!store.validate_local_cli_token(&local_cli_token(&[43u8; 32])));
        assert!(!store.validate_local_cli_token(""));

        let original = pair_token(&store);
        let mut remote = original.clone();
        for _ in 0..70 {
            remote = store.refresh_token(&remote).unwrap();
        }
        assert!(!store.validate_token(&original), "old remote token was evicted");
        assert!(store.validate_local_cli_token(&local));
        for record in &mut store.inner.lock().tokens {
            record.created_at = SystemTime::now() - Duration::from_secs(TOKEN_TTL_SECS + 1);
        }
        assert!(!store.validate_token(&remote), "remote TTL is still enforced");
        assert!(store.validate_local_cli_token(&local));
        let ids: Vec<_> = store.inner.lock().tokens.iter().map(|r| r.id.clone()).collect();
        for token in ids {
            assert!(store.revoke_token(&token));
        }
        assert!(store.validate_local_cli_token(&local));
        let restarted = test_store();
        assert!(restarted.validate_local_cli_token(&local));
        assert!(restarted.list_tokens().is_empty());
        assert!(!restarted.validate_token(&local));
        std::fs::remove_dir_all(store.tokens_path.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(restarted.tokens_path.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn local_cli_http_auth_requires_proof_and_a_transport_loopback_peer() {
        use axum::http::StatusCode;
        use std::net::SocketAddr;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let local = local_cli_token(&[42u8; 32]);
        for peer in [
            Some("127.0.0.1:1"), Some("[::1]:1"),
            Some("192.0.2.1:1"), Some("[2001:db8::1]:1"), None,
        ] {
            let store = Arc::new(test_store());
            let remote = pair_token(&store);
            let (bridge_tx, _) = bridge::bridge_channel();
            let mut router = test_router(store.clone(), bridge_tx);
            // Inject transport metadata, not headers. Omitting it must fail closed.
            if let Some(peer) = peer {
                router = router.layer(axum::Extension(axum::extract::ConnectInfo(
                    peer.parse::<SocketAddr>().unwrap(),
                )));
            }
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                axum::serve(listener, router.into_make_service()).await.unwrap();
            });
            let expected = if matches!(peer, Some("127.0.0.1:1" | "[::1]:1")) {
                StatusCode::OK
            } else {
                StatusCode::UNAUTHORIZED
            };
            let response = client.get(format!("{base}/v1/tokens"))
                .bearer_auth(&local)
                .header("X-Forwarded-For", "127.0.0.1")
                .header("Forwarded", "for=127.0.0.1")
                .header("Host", "localhost")
                .send().await.unwrap();
            assert_eq!(response.status(), expected, "transport peer {peer:?}");
            for token in ["not-a-token".to_string(), local_cli_token(&[43u8; 32])] {
                assert_eq!(
                    client.get(format!("{base}/v1/tokens")).bearer_auth(token)
                        .send().await.unwrap().status(),
                    StatusCode::UNAUTHORIZED,
                );
            }
            for path in [
                "/v1/state", "/v1/actions", "/v1/browser", "/v1/tokens",
                "/v1/auth/reload", "/v1/refresh",
            ] {
                assert_eq!(
                    client.get(format!("{base}{path}"))
                        .header("Upgrade", "websocket")
                        .send().await.unwrap().status(),
                    StatusCode::UNAUTHORIZED,
                    "unauthenticated request must not bypass {path}",
                );
            }
            assert_eq!(
                client.get(format!("{base}/v1/tokens")).bearer_auth(&remote)
                    .send().await.unwrap().status(),
                StatusCode::OK,
                "remote pairing still works",
            );
            let id = store.list_tokens()[0].id.clone();
            assert!(store.revoke_token(&id));
            assert_eq!(
                client.get(format!("{base}/v1/tokens")).bearer_auth(&remote)
                    .send().await.unwrap().status(),
                StatusCode::UNAUTHORIZED,
            );
            server.abort();
            std::fs::remove_dir_all(store.tokens_path.parent().unwrap()).unwrap();
        }
    }

    /// Helper: pair and return a valid token.
    fn pair_token(store: &AuthStore) -> String {
        let code = store.get_or_create_code();
        store
            .try_pair(&code, test_ip())
            .expect("pairing should succeed")
    }

    #[test]
    fn refresh_valid_token_returns_new_different_token() {
        let store = test_store();
        let original = pair_token(&store);

        let refreshed = store
            .refresh_token(&original)
            .expect("refresh should succeed");
        assert_ne!(
            original, refreshed,
            "refreshed token should differ from original"
        );
    }

    #[test]
    fn refresh_invalid_token_returns_err() {
        let store = test_store();
        let result = store.refresh_token("totally-bogus-token");
        assert!(result.is_err(), "refreshing invalid token should fail");
    }

    #[test]
    fn both_tokens_valid_after_refresh() {
        let store = test_store();
        let original = pair_token(&store);

        let refreshed = store
            .refresh_token(&original)
            .expect("refresh should succeed");

        assert!(
            store.validate_token(&original),
            "original token should still be valid"
        );
        assert!(
            store.validate_token(&refreshed),
            "refreshed token should be valid"
        );
    }

    #[test]
    fn file_based_pair_succeeds_and_deletes_file() {
        let store = test_store();
        let code = generate_pairing_code();

        // Write code to the store's isolated pair_code_path
        std::fs::write(&store.pair_code_path, &code).expect("write pair_code");

        let result = store.try_pair(&code, test_ip());
        assert!(result.is_ok(), "file-based pairing should succeed");
        assert!(
            !store.pair_code_path.exists(),
            "pair_code file should be deleted after successful pairing"
        );
    }

    #[test]
    fn no_in_memory_code_and_no_file_returns_invalid() {
        let store = test_store();
        // No in-memory code, no file (temp dir is empty by default)
        let result = store.try_pair("ABCD-EFGH", test_ip());
        assert!(matches!(result, Err(PairError::InvalidCode)));
    }

    #[test]
    fn persisted_tokens_survive_reload() {
        let secret = vec![99u8; 32];

        // Create a store, pair a token (which saves to the store's temp dir)
        let store = AuthStore::with_secret(secret.clone());
        let token = pair_token(&store);
        assert!(store.validate_token(&token));

        // Load tokens back from the same temp path into a fresh store
        let loaded_tokens = load_tokens_from(&store.tokens_path);
        assert!(!loaded_tokens.is_empty(), "tokens should load from disk");

        let store2 = AuthStore {
            inner: Mutex::new(AuthStoreInner {
                app_secret: secret,
                current_code: None,
                code_created_at: Instant::now(),
                tokens: loaded_tokens,
                rate_limiter: RateLimiter::new(),
            }),
            tokens_path: store.tokens_path.clone(),
            pair_code_path: store.pair_code_path.clone(),
        };

        assert!(
            store2.validate_token(&token),
            "token should validate against reloaded store"
        );
    }

    #[test]
    fn list_tokens_returns_non_expired() {
        let store = test_store();
        let _token1 = pair_token(&store);
        // Generate a fresh code for second pairing
        let code2 = store.generate_fresh_code();
        let _token2 = store
            .try_pair(&code2, test_ip())
            .expect("second pairing should succeed");

        let tokens = store.list_tokens();
        assert_eq!(tokens.len(), 2, "should list 2 paired tokens");

        // Each token should have valid metadata
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        for info in &tokens {
            assert!(!info.id.is_empty());
            assert!(info.created_at <= now);
            assert!(info.last_used_at <= now);
            assert!(info.expires_at > now);
        }
    }

    #[test]
    fn revoke_token_removes_by_id() {
        let store = test_store();
        let token1 = pair_token(&store);
        let code2 = store.generate_fresh_code();
        let token2 = store
            .try_pair(&code2, test_ip())
            .expect("second pairing should succeed");

        let tokens = store.list_tokens();
        assert_eq!(tokens.len(), 2);

        // Revoke the first token by ID
        let id_to_revoke = tokens[0].id.clone();
        assert!(
            store.revoke_token(&id_to_revoke),
            "revoke should return true"
        );

        let remaining = store.list_tokens();
        assert_eq!(remaining.len(), 1, "should have 1 token after revoke");
        assert_ne!(
            remaining[0].id, id_to_revoke,
            "revoked token should be gone"
        );

        // The revoked token should fail validation, the other should pass
        // (We don't know which token maps to which ID, so just verify counts)
        let valid_count = [&token1, &token2]
            .iter()
            .filter(|t| store.validate_token(t))
            .count();
        assert_eq!(valid_count, 1, "exactly one token should still be valid");
    }

    #[test]
    fn revoke_nonexistent_returns_false() {
        let store = test_store();
        assert!(
            !store.revoke_token("nonexistent-id"),
            "revoking nonexistent token should return false"
        );
    }

    #[test]
    fn rate_limiter_prunes_empty_ip_entries() {
        let mut limiter = RateLimiter::new();
        let ip1 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));

        // Record attempts from two IPs
        assert!(limiter.check(ip1).is_ok());
        assert!(limiter.check(ip2).is_ok());
        assert_eq!(limiter.per_ip.len(), 2);

        // Manually expire ip1's timestamps so the next check prunes them
        for t in limiter.per_ip.get_mut(&ip1).unwrap() {
            *t = Instant::now() - Duration::from_secs(120);
        }

        // A check from ip2 triggers pruning; ip1's empty entry should be removed
        assert!(limiter.check(ip2).is_ok());
        assert!(
            !limiter.per_ip.contains_key(&ip1),
            "empty IP entry should be pruned"
        );
        assert!(limiter.per_ip.contains_key(&ip2));
    }

    #[test]
    fn save_load_round_trip_filters_expired() {
        let store = test_store();
        let now = SystemTime::now();
        let expired_time = now - Duration::from_secs(TOKEN_TTL_SECS + 1);
        let valid_time = now - Duration::from_secs(100);

        let tokens = vec![
            TokenRecord {
                id: "expired".to_string(),
                token_hmac: vec![1, 2, 3],
                created_at: expired_time,
                last_used_at: Mutex::new(now),
                name: None,
            },
            TokenRecord {
                id: "valid".to_string(),
                token_hmac: vec![4, 5, 6],
                created_at: valid_time,
                last_used_at: Mutex::new(now),
                name: None,
            },
        ];

        save_tokens_to(&store.tokens_path, &tokens);
        let loaded = load_tokens_from(&store.tokens_path);

        assert_eq!(loaded.len(), 1, "only non-expired token should survive");
        assert_eq!(loaded[0].id, "valid");
        assert_eq!(loaded[0].token_hmac, vec![4, 5, 6]);
    }

    #[test]
    fn reload_tokens_picks_up_externally_written_token() {
        let store = test_store();

        // Pair a token through normal flow
        let token1 = pair_token(&store);
        assert!(store.validate_token(&token1));

        // Simulate an external tool writing a new token directly to disk
        let external_token = "external-test-token-value";
        let external_hmac = compute_hmac(&[42u8; 32], external_token.as_bytes());
        let now_unix = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let persisted = vec![
            // Keep existing tokens by re-reading
            PersistedToken {
                id: "original".into(),
                token_hmac: base64::engine::general_purpose::STANDARD
                    .encode(&store.inner.lock().tokens[0].token_hmac),
                created_at: now_unix,
            },
            PersistedToken {
                id: "external".into(),
                token_hmac: base64::engine::general_purpose::STANDARD.encode(&external_hmac),
                created_at: now_unix,
            },
        ];
        let json = serde_json::to_string(&persisted).unwrap();
        std::fs::write(&store.tokens_path, json).unwrap();

        // Before reload: external token is NOT valid in memory
        assert!(!store.validate_token(external_token));

        // Reload from disk
        store.reload_tokens();

        // After reload: both tokens are valid
        assert!(
            store.validate_token(&token1),
            "original token should still work"
        );
        assert!(
            store.validate_token(external_token),
            "externally written token should be valid after reload"
        );
    }
}
