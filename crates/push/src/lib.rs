//! Web Push for labdesk: message encryption (RFC 8291, aes128gcm), VAPID (RFC 8292) and delivery.
//!
//! - Pure Rust crypto (RustCrypto). No OpenSSL.
//! - Delivery runs the system `curl` (built into Windows 10 and later), so the app needs no TLS stack.
//! - Keys and subscriptions live in `push.json` in the data folder, never in the event store.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Record size written in the aes128gcm header. One record holds the whole message.
const RECORD_SIZE: u32 = 4096;
/// Largest plaintext that fits one record: record size minus the AES-GCM tag and the delimiter.
pub const MAX_PAYLOAD: usize = RECORD_SIZE as usize - 16 - 1;

/// A browser's push subscription (`PushSubscription.toJSON()`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Subscription {
    pub endpoint: String,
    pub keys: SubscriptionKeys,
    /// When it was added (ms since epoch).
    #[serde(default)]
    pub added: i64,
    /// Short device label from the browser, for the settings list.
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SubscriptionKeys {
    pub p256dh: String,
    pub auth: String,
}

/// Encrypt `plaintext` for one subscriber (RFC 8291). `as_secret` and `salt` must be fresh for
/// every message; they are parameters only so the RFC test vector can be checked.
pub fn encrypt(ua_public: &[u8], auth_secret: &[u8], plaintext: &[u8], as_secret: &SecretKey, salt: &[u8; 16]) -> Result<Vec<u8>> {
    if plaintext.len() > MAX_PAYLOAD {
        bail!("push payload too large ({} bytes)", plaintext.len());
    }
    let ua = PublicKey::from_sec1_bytes(ua_public).map_err(|_| anyhow!("subscription key is not a P-256 point"))?;
    let as_public = as_secret.public_key().to_encoded_point(false);
    let ua_point = ua.to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(as_secret.to_nonzero_scalar(), ua.as_affine());

    // IKM = HKDF(salt = auth_secret, ikm = ecdh_secret, info = "WebPush: info\0" || ua || as, 32)
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(ua_point.as_bytes());
    key_info.extend_from_slice(as_public.as_bytes());
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes())
        .expand(&key_info, &mut ikm)
        .map_err(|_| anyhow!("hkdf"))?;

    // CEK and nonce from HKDF(salt, IKM).
    let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    let mut nonce = [0u8; 12];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|_| anyhow!("hkdf"))?;
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| anyhow!("hkdf"))?;

    // One record: plaintext, then the last-record delimiter 0x02.
    let mut padded = plaintext.to_vec();
    padded.push(2);
    let cipher = Aes128Gcm::new_from_slice(&cek).map_err(|_| anyhow!("aes key"))?;
    let sealed = cipher.encrypt(Nonce::from_slice(&nonce), padded.as_slice()).map_err(|_| anyhow!("aes-gcm"))?;

    // Header: salt (16) || record size (4, big-endian) || key id length (1) || key id (sender key).
    let mut out = Vec::with_capacity(86 + sealed.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(as_public.as_bytes().len() as u8);
    out.extend_from_slice(as_public.as_bytes());
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// The origin of a push endpoint (`https://host[:port]`), the VAPID audience.
fn origin(endpoint: &str) -> Result<String> {
    let rest = endpoint.strip_prefix("https://").ok_or_else(|| anyhow!("push endpoint must be https"))?;
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || host.contains(['@', ' ', '?', '#']) {
        bail!("bad push endpoint");
    }
    Ok(format!("https://{host}"))
}

/// A signed VAPID token (RFC 8292) for `aud`, valid for 12 hours.
fn vapid_token(key: &SigningKey, aud: &str, sub: &str, now: u64) -> String {
    let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = B64.encode(serde_json::json!({ "aud": aud, "exp": now + 12 * 3600, "sub": sub }).to_string());
    let input = format!("{header}.{claims}");
    let sig: Signature = key.sign(input.as_bytes());
    format!("{input}.{}", B64.encode(sig.to_bytes()))
}

#[derive(Default, Serialize, Deserialize)]
struct PushFile {
    /// VAPID private key, base64url (32 bytes).
    #[serde(rename = "vapidPrivate", default)]
    vapid_private: String,
    #[serde(default)]
    subscriptions: Vec<Subscription>,
}

/// Outcome of one delivery.
#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub label: String,
    /// HTTP status from the push service, or 0 when curl failed.
    pub status: u16,
    pub error: Option<String>,
    /// The subscription is gone (404/410) and was removed.
    pub removed: bool,
}

/// The app's VAPID key and the subscribed devices, saved in `push.json`.
pub struct Push {
    path: PathBuf,
    key: SigningKey,
    /// VAPID `sub` claim: a contact the push service may use. Not the user's address by default.
    contact: String,
    subs: Mutex<Vec<Subscription>>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Push {
    /// Load `push.json` from `data_dir`, creating the VAPID key on first use.
    pub fn open(data_dir: &Path, contact: Option<String>) -> Result<Self> {
        let path = data_dir.join("push.json");
        let mut file: PushFile = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).with_context(|| format!("read {}", path.display()))?,
            Err(_) => PushFile::default(),
        };
        let secret = match B64.decode(file.vapid_private.trim()).ok().and_then(|b| SecretKey::from_slice(&b).ok()) {
            Some(k) => k,
            None => {
                let k = loop {
                    let bytes: [u8; 32] = rand::random();
                    if let Ok(k) = SecretKey::from_slice(&bytes) {
                        break k;
                    }
                };
                file.vapid_private = B64.encode(k.to_bytes());
                k
            }
        };
        let push = Self {
            path,
            key: SigningKey::from(secret),
            contact: contact.unwrap_or_else(|| "mailto:labdesk@example.com".into()),
            subs: Mutex::new(file.subscriptions),
        };
        push.save()?;
        Ok(push)
    }

    fn save(&self) -> Result<()> {
        let file = PushFile {
            vapid_private: B64.encode(SecretKey::from(self.key.as_nonzero_scalar()).to_bytes()),
            subscriptions: self.subs.lock().unwrap().clone(),
        };
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&file)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// The public key browsers need to subscribe (`applicationServerKey`), base64url.
    pub fn public_key(&self) -> String {
        B64.encode(self.key.verifying_key().to_encoded_point(false).as_bytes())
    }

    pub fn subscriptions(&self) -> Vec<Subscription> {
        self.subs.lock().unwrap().clone()
    }

    /// Add or refresh a subscription. Checks the endpoint and keys first.
    pub fn subscribe(&self, mut sub: Subscription) -> Result<()> {
        origin(&sub.endpoint)?;
        let p256dh = B64.decode(sub.keys.p256dh.trim_end_matches('=')).map_err(|_| anyhow!("bad p256dh"))?;
        PublicKey::from_sec1_bytes(&p256dh).map_err(|_| anyhow!("p256dh is not a P-256 point"))?;
        let auth = B64.decode(sub.keys.auth.trim_end_matches('=')).map_err(|_| anyhow!("bad auth"))?;
        if auth.len() != 16 {
            bail!("auth secret must be 16 bytes");
        }
        sub.added = now_ms();
        sub.label = sub.label.chars().take(60).collect();
        {
            let mut subs = self.subs.lock().unwrap();
            subs.retain(|s| s.endpoint != sub.endpoint);
            subs.push(sub);
            // A handful of devices at most; drop the oldest beyond that.
            let extra = subs.len().saturating_sub(10);
            subs.drain(..extra);
        }
        self.save()
    }

    pub fn unsubscribe(&self, endpoint: &str) -> Result<bool> {
        let removed = {
            let mut subs = self.subs.lock().unwrap();
            let before = subs.len();
            subs.retain(|s| s.endpoint != endpoint);
            subs.len() != before
        };
        self.save()?;
        Ok(removed)
    }

    /// Encrypt and POST `payload` to every subscription. Gone subscriptions (404/410) are removed.
    pub async fn send_all(&self, payload: &serde_json::Value, urgent: bool) -> Vec<Delivery> {
        let body = payload.to_string();
        let mut out = Vec::new();
        for sub in self.subscriptions() {
            let result = self.send_one(&sub, body.as_bytes(), urgent).await;
            let d = match result {
                Ok(status) => Delivery {
                    label: sub.label.clone(),
                    status,
                    error: None,
                    removed: status == 404 || status == 410,
                },
                Err(e) => Delivery { label: sub.label.clone(), status: 0, error: Some(format!("{e:#}")), removed: false },
            };
            if d.removed {
                let _ = self.unsubscribe(&sub.endpoint);
            }
            if !(200..300).contains(&d.status) {
                tracing::warn!("push to {:?}: status {} {:?}", d.label, d.status, d.error);
            }
            out.push(d);
        }
        out
    }

    async fn send_one(&self, sub: &Subscription, plaintext: &[u8], urgent: bool) -> Result<u16> {
        let ua_public = B64.decode(sub.keys.p256dh.trim_end_matches('='))?;
        let auth = B64.decode(sub.keys.auth.trim_end_matches('='))?;
        let eph = loop {
            let bytes: [u8; 32] = rand::random();
            if let Ok(k) = SecretKey::from_slice(&bytes) {
                break k;
            }
        };
        let salt: [u8; 16] = rand::random();
        let body = encrypt(&ua_public, &auth, plaintext, &eph, &salt)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let token = vapid_token(&self.key, &origin(&sub.endpoint)?, &self.contact, now);
        let auth_header = format!("Authorization: vapid t={token}, k={}", self.public_key());
        post_with_curl(&sub.endpoint, &body, &auth_header, urgent).await
    }
}

/// POST `body` with the system curl. Returns the HTTP status.
async fn post_with_curl(endpoint: &str, body: &[u8], auth_header: &str, urgent: bool) -> Result<u16> {
    use tokio::io::AsyncWriteExt;
    let mut cmd = tokio::process::Command::new("curl");
    cmd.args(["-sS", "--max-time", "20", "-X", "POST", "-o", "-", "-w", "\n%{http_code}"])
        .args(["-H", "TTL: 86400"])
        .args(["-H", "Content-Encoding: aes128gcm"])
        .args(["-H", "Content-Type: application/octet-stream"])
        .args(["-H", if urgent { "Urgency: high" } else { "Urgency: normal" }])
        .args(["-H", auth_header])
        .args(["--data-binary", "@-", "--", endpoint])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // No console window flashes on the desktop.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().context("run curl")?;
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("curl stdin"))?;
    stdin.write_all(body).await?;
    drop(stdin);
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| anyhow!("curl timed out"))??;
    let text = String::from_utf8_lossy(&out.stdout);
    let (resp, code) = text.rsplit_once('\n').unwrap_or(("", &text));
    let status: u16 = code.trim().parse().unwrap_or(0);
    if status == 0 {
        bail!("curl failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    if !(200..300).contains(&status) {
        tracing::debug!("push service said {status}: {}", resp.chars().take(300).collect::<String>());
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(s: &str) -> Vec<u8> {
        B64.decode(s.replace(' ', "")).unwrap()
    }

    /// RFC 8291 Section 5 and Appendix A.
    #[test]
    fn rfc8291_example() {
        let as_secret = SecretKey::from_slice(&b64("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        assert_eq!(
            as_secret.public_key().to_encoded_point(false).as_bytes(),
            b64("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIg Dll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8").as_slice()
        );
        let ua_public = b64("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcx aOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let auth = b64("BTBZMqHH6r4Tts7J_aSIgg");
        let salt: [u8; 16] = b64("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let plaintext = b"When I grow up, I want to be a watermelon";
        assert_eq!(plaintext.as_slice(), b64("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24").as_slice());

        let out = encrypt(&ua_public, &auth, plaintext, &as_secret, &salt).unwrap();
        let expected = b64(
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml\
             mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT\
             pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN",
        );
        // 86-byte header + 41 + 1 delimiter + 16 tag. (The RFC example says Content-Length 145, but its body is 144 bytes.)
        assert_eq!(out.len(), 144);
        assert_eq!(out, expected);
    }

    #[test]
    fn vapid_token_verifies() {
        use p256::ecdsa::VerifyingKey;
        use p256::ecdsa::signature::Verifier;
        let key = SigningKey::from(SecretKey::from_slice(&[7u8; 32]).unwrap());
        let t = vapid_token(&key, "https://fcm.googleapis.com", "mailto:labdesk@example.com", 1_000);
        let (input, sig) = t.rsplit_once('.').unwrap();
        let sig = Signature::from_slice(&B64.decode(sig).unwrap()).unwrap();
        VerifyingKey::from(&key).verify(input.as_bytes(), &sig).unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&B64.decode(input.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["exp"], 1_000 + 12 * 3600);
    }

    #[test]
    fn endpoints_must_be_https() {
        assert_eq!(origin("https://fcm.googleapis.com/fcm/send/abc").unwrap(), "https://fcm.googleapis.com");
        assert!(origin("http://example.com/x").is_err());
        assert!(origin("file:///c:/x").is_err());
        assert!(origin("https://user@evil/x").is_err());
    }

    #[test]
    fn keys_persist_and_bad_subscriptions_are_refused() {
        let dir = std::env::temp_dir().join(format!("labdesk-push-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = Push::open(&dir, None).unwrap();
        let key = a.public_key();
        assert_eq!(B64.decode(&key).unwrap().len(), 65);
        let good = Subscription {
            endpoint: "https://push.example.net/push/x".into(),
            keys: SubscriptionKeys {
                p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
                auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
            },
            added: 0,
            label: "phone".into(),
        };
        a.subscribe(good.clone()).unwrap();
        a.subscribe(good.clone()).unwrap();
        let mut bad = good.clone();
        bad.keys.auth = "AAAA".into();
        assert!(a.subscribe(bad).is_err());
        drop(a);
        let b = Push::open(&dir, None).unwrap();
        assert_eq!(b.public_key(), key, "the VAPID key survives a restart");
        assert_eq!(b.subscriptions().len(), 1);
        assert!(b.unsubscribe(&good.endpoint).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
