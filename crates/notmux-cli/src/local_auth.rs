//! The app secret, the local CLI token and pairing codes: shared by the CLI
//! and the app's remote server (`remote::auth` re-exports them).

use base64::Engine as _;
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Domain-separated proof of access to the owner's protected app secret.
/// Never persist this as a remote token or send it off the loopback interface.
pub fn local_cli_token(secret: &[u8]) -> String {
    let proof = compute_hmac(secret, b"notmux/local-cli/v1");
    format!("local-{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(proof))
}

/// Compute HMAC-SHA256.
pub fn compute_hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC key length is always valid");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Path to the file-based pairing code (written by `notmux pair` CLI).
pub fn pair_code_path() -> std::path::PathBuf {
    notmux_config::persistence::config_dir().join("pair_code")
}

/// Generate a pairing code: "XXXX-XXXX" from base32 alphabet (A-Z, 2-7).
pub fn generate_pairing_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut rng = rand::thread_rng();
    let mut code = String::with_capacity(9);

    for i in 0..8 {
        if i == 4 {
            code.push('-');
        }
        let idx = rng.gen_range(0..ALPHABET.len());
        code.push(ALPHABET[idx] as char);
    }

    code
}

/// Path to the app secret file.
pub fn secret_path() -> std::path::PathBuf {
    notmux_config::persistence::config_dir().join("remote_secret")
}
