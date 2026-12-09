use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// Simple bearer-token auth.
/// Password is the same as the router web UI admin password.
/// Hash scheme: double-SHA256 matching the ZTE web UI.
pub struct AuthState {
    /// SHA256(password) uppercase hex — stored so we can verify login attempts.
    password_hash: Mutex<Option<String>>,
    /// Active bearer tokens mapped to monotonic expiry instants.
    tokens: Mutex<Vec<Token>>,
}

struct Token {
    value: String,
    expires: Instant,
}

const TOKEN_TTL: Duration = Duration::from_secs(3600); // 1 hour
const MAX_ACTIVE_TOKENS: usize = 64;

impl AuthState {
    pub fn new() -> Self {
        Self {
            password_hash: Mutex::new(None),
            tokens: Mutex::new(Vec::new()),
        }
    }

    /// Set the admin password (called once at startup from env or config).
    pub fn set_password(&self, password: &str) {
        let hash = format!("{:X}", Sha256::digest(password.as_bytes()));
        *self.password_hash.lock().unwrap() = Some(hash);
    }

    /// Check if a password has been configured.
    pub fn has_password(&self) -> bool {
        self.password_hash.lock().unwrap().is_some()
    }

    /// Verify a device-connection login without creating an administrative session.
    pub fn verify_password(&self, password: &str) -> bool {
        let hash = format!("{:X}", Sha256::digest(password.as_bytes()));
        self.password_hash.lock().unwrap().as_deref() == Some(&hash)
    }

    /// Attempt login with plaintext password. Returns bearer token on success.
    pub fn login(&self, password: &str) -> Option<String> {
        let hash = format!("{:X}", Sha256::digest(password.as_bytes()));
        let stored = self.password_hash.lock().unwrap();
        if stored.as_deref() != Some(&hash) {
            return None;
        }
        drop(stored);

        let token = hex::encode(uuid::Uuid::new_v4().as_bytes());
        let now = Instant::now();

        let mut tokens = self.tokens.lock().unwrap();
        // Prune expired
        tokens.retain(|t| t.expires > now);
        while tokens.len() >= MAX_ACTIVE_TOKENS {
            tokens.remove(0);
        }
        tokens.push(Token {
            value: token.clone(),
            expires: now + TOKEN_TTL,
        });
        Some(token)
    }

    /// Validate a bearer token.
    pub fn validate(&self, token: &str) -> bool {
        let now = Instant::now();
        let tokens = self.tokens.lock().unwrap();
        tokens.iter().any(|t| t.value == token && t.expires > now)
    }
}

mod hex {
    pub fn encode(bytes: impl AsRef<[u8]>) -> String {
        bytes
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_issues_unique_bounded_tokens_and_validates() {
        let auth = AuthState::new();
        auth.set_password("secret");
        let t1 = auth.login("secret").unwrap();
        let t2 = auth.login("secret").unwrap();
        assert_ne!(t1, t2);
        assert!(auth.validate(&t1));
        assert!(auth.validate(&t2));
        for _ in 0..MAX_ACTIVE_TOKENS + 5 {
            auth.login("secret").unwrap();
        }
        assert_eq!(auth.tokens.lock().unwrap().len(), MAX_ACTIVE_TOKENS);
        assert!(!auth.validate(&t1));
    }
}
