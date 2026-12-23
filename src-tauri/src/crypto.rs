//! E2EE-Wire-Format, byte-genau wie in project-docs `simple-notes-sync/e2ee/format.md`
//! (festgeschrieben 16.12.2026). Gegenstück zu `crypto/E2eeCrypto.kt` der Android-App, beide prüfen
//! sich gegen dieselbe `testdata/e2ee-vectors.json`.
//!
//! Container für alles: `"SNC1" · 0x01 · Nonce (12) · Ciphertext ‖ Tag (16)`, AES-256-GCM,
//! AAD = `0x01 ‖ UTF-8(Kontext)`. Der Kontext bindet den Inhalt an Dateiname und Zweck.

use aes_gcm::aead::{Aead, Generate, KeyInit, Nonce, Payload};
use aes_gcm::Aes256Gcm;
use serde_json::{json, Map, Value};
use sha2::Sha256;

pub const KEY_BYTES: usize = 32;
pub const FOLDERS: &str = "folders";
pub const DELETIONS: &str = "deletions";
pub const WRAP_PASSPHRASE: &str = "wrap:passphrase";
pub const WRAP_RECOVERY: &str = "wrap:recovery";
pub const CANARY: &str = "canary";
pub const FORMAT: &str = "simple-notes-e2ee";

const MAGIC: &[u8] = b"SNC1";
const VERSION: u8 = 1;
const NONCE_BYTES: usize = 12;
const HEADER_BYTES: usize = 4 + 1 + NONCE_BYTES;
/// So viel länger als der Klartext ist eine versiegelte Datei.
pub const MIN_SEALED_BYTES: usize = HEADER_BYTES + 16;
/// Geschrieben wird immer dieser Wert, weniger nimmt [`Marker::parse`] nicht an.
const MIN_ITERATIONS: u32 = 600_000;
const MAX_ITERATIONS: u64 = 10_000_000;
const SALT_BYTES: usize = 16;
const RECOVERY_ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const RECOVERY_LENGTH: usize = 24;
const RECOVERY_RANDOM_BYTES: usize = 15;
const RECOVERY_GROUP: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("{0}")]
    Invalid(String),
    /// `e2ee.json` einer neueren Version: App aktualisieren, nie als Fehler, der etwas löscht.
    #[error("e2ee.json has version {0}")]
    NewerVersion(u64),
}

fn error(message: impl Into<String>) -> CryptoError {
    CryptoError::Invalid(message.into())
}

pub fn note_context(id: &str) -> String {
    format!("note:{}", id.to_ascii_lowercase())
}

pub fn asset_context(file_name: &str) -> String {
    format!("asset:{file_name}")
}

fn cipher(key: &[u8]) -> Result<Aes256Gcm, CryptoError> {
    Aes256Gcm::new_from_slice(key).map_err(|_| error("AES-256 key expected"))
}

fn aad(context: &str) -> Vec<u8> {
    [&[VERSION], context.as_bytes()].concat()
}

/// Zufall vom Betriebssystem, `T` ist ein Byte-Array.
fn random<T: Generate>() -> Result<T, CryptoError> {
    T::try_generate().map_err(|e| error(format!("no random bytes: {e}")))
}

/// Neuer Masterkey. Er entsteht einmal beim Einschalten und ändert sich nie.
pub fn generate_master_key() -> Result<[u8; KEY_BYTES], CryptoError> {
    random()
}

/// Versiegelt mit einer Zufalls-Nonce. Derselbe Text ergibt jedes Mal andere Bytes.
pub fn seal(key: &[u8], context: &str, plain: &[u8]) -> Result<Vec<u8>, CryptoError> {
    seal_with_nonce(key, context, plain, &random()?)
}

/// Mit fester Nonce direkt nur für die Testvektoren, sonst über [`seal`].
fn seal_with_nonce(
    key: &[u8],
    context: &str,
    plain: &[u8],
    nonce: &[u8; NONCE_BYTES],
) -> Result<Vec<u8>, CryptoError> {
    let aad = aad(context);
    let sealed = cipher(key)?
        .encrypt(
            &Nonce::<Aes256Gcm>::from(*nonce),
            Payload {
                msg: plain,
                aad: &aad,
            },
        )
        .map_err(|_| error("encryption failed"))?;
    Ok([MAGIC, &[VERSION], nonce, &sealed].concat())
}

/// Fehler bei falschem Schlüssel oder Kontext, Kürzung und fremdem Format.
pub fn open(key: &[u8], context: &str, sealed: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if sealed.len() < MIN_SEALED_BYTES {
        return Err(error(format!(
            "container too short: {} bytes",
            sealed.len()
        )));
    }
    if &sealed[..4] != MAGIC || sealed[4] != VERSION {
        return Err(error("not an SNC1 version 1 container"));
    }
    let nonce: [u8; NONCE_BYTES] = sealed[5..HEADER_BYTES].try_into().expect("12 bytes");
    let aad = aad(context);
    cipher(key)?
        .decrypt(
            &Nonce::<Aes256Gcm>::from(nonce),
            Payload {
                msg: &sealed[HEADER_BYTES..],
                aad: &aad,
            },
        )
        .map_err(|_| error(format!("decryption failed for {context}")))
}

/// Beginnt `bytes` wie ein Container dieser Version? Leer oder mitten im Kopf zu Ende zählt auch, eine
/// andere Version nicht.
pub fn starts_like_ours(bytes: &[u8]) -> bool {
    let head = [MAGIC, &[VERSION]].concat();
    bytes.starts_with(&head) || head.starts_with(bytes)
}

/// KEK aus Passphrase oder kanonischem Recovery-Code: NFC, UTF-8, PBKDF2-HMAC-SHA256.
pub fn kek(secret: &str, salt: &[u8], iterations: u32) -> [u8; KEY_BYTES] {
    let nfc = icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(secret);
    pbkdf2::pbkdf2_hmac_array::<Sha256, KEY_BYTES>(nfc.as_bytes(), salt, iterations)
}

/// Neuer Recovery-Code (120 Bit), wie er angezeigt wird: `ABCD-EFGH-JKMN-PQRS-TVWX-YZ01`.
pub fn generate_recovery_code() -> Result<String, CryptoError> {
    Ok(recovery_code(&random()?))
}

/// Je 5 Bit von vorn, höchstes Bit zuerst: 15 Byte ergeben genau 24 Zeichen, ohne Bias.
fn recovery_code(random: &[u8; RECOVERY_RANDOM_BYTES]) -> String {
    let bits = random.iter().fold(0u128, |n, b| n << 8 | u128::from(*b));
    let mut code = String::new();
    for i in 0..RECOVERY_LENGTH {
        if i > 0 && i % RECOVERY_GROUP == 0 {
            code.push('-');
        }
        let index = (bits >> (5 * (RECOVERY_LENGTH - 1 - i))) & 31;
        code.push(char::from(RECOVERY_ALPHABET[index as usize]));
    }
    code
}

/// Eingabe → kanonischer Recovery-Code (Crockford-Base32, 24 Zeichen), `None` bei falschem Format.
/// Alles außer ASCII-Buchstaben und -Ziffern fällt weg, O wird 0, I und L werden 1.
pub fn normalize_recovery_code(input: &str) -> Option<String> {
    let code: String = input
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    let valid =
        code.len() == RECOVERY_LENGTH && code.bytes().all(|b| RECOVERY_ALPHABET.contains(&b));
    valid.then_some(code)
}

struct Kek {
    salt: Vec<u8>,
    iterations: u32,
    wrap: Vec<u8>,
}

/// Inhalt von `<sf>-e2ee/e2ee.json`. [`Marker::parse`] prüft alles, bevor gerechnet wird, denn die
/// Datei kommt vom Server.
pub struct Marker {
    passphrase: Kek,
    recovery: Kek,
    canary: Vec<u8>,
}

impl Marker {
    /// Text einer neuen `e2ee.json` für `master_key`, mit frischen Salts und Nonces. Rechnet
    /// zweimal PBKDF2, also nicht auf einem async-Thread. Die Mindestlänge der Passphrase prüft der
    /// Aufrufer, hier scheitert nur eine leere.
    pub fn create(
        master_key: &[u8; KEY_BYTES],
        passphrase: &str,
        recovery_code: &str,
    ) -> Result<String, CryptoError> {
        let salts = [random()?, random()?];
        let nonces = [random()?, random()?, random()?];
        Self::create_with(master_key, passphrase, recovery_code, salts, nonces)
    }

    /// Mit festen Salts (Passphrase, Recovery) und Nonces (dazu die Canary) direkt nur für die
    /// Testvektoren, sonst über [`Marker::create`].
    fn create_with(
        master_key: &[u8; KEY_BYTES],
        passphrase: &str,
        recovery_code: &str,
        salts: [[u8; SALT_BYTES]; 2],
        nonces: [[u8; NONCE_BYTES]; 3],
    ) -> Result<String, CryptoError> {
        if passphrase.is_empty() {
            return Err(error("empty passphrase"));
        }
        let code = normalize_recovery_code(recovery_code)
            .ok_or_else(|| error("invalid recovery code format"))?;
        let wrap = |secret: &str, context: &str, i: usize| -> Result<Value, CryptoError> {
            let kek = kek(secret, &salts[i], MIN_ITERATIONS);
            Ok(json!({
                "salt": hex::encode(salts[i]),
                "iterations": MIN_ITERATIONS,
                "wrap": hex::encode(seal_with_nonce(&kek, context, master_key, &nonces[i])?),
            }))
        };
        let canary = seal_with_nonce(master_key, CANARY, FORMAT.as_bytes(), &nonces[2])?;
        Ok(json!({
            "format": FORMAT,
            "version": VERSION,
            "passphrase": wrap(passphrase, WRAP_PASSPHRASE, 0)?,
            "recovery": wrap(&code, WRAP_RECOVERY, 1)?,
            "canary": hex::encode(canary),
        })
        .to_string())
    }

    pub fn parse(json: &str) -> Result<Self, CryptoError> {
        let root: Value =
            serde_json::from_str(json).map_err(|e| error(format!("e2ee.json is not JSON: {e}")))?;
        let root = root.as_object().ok_or_else(|| invalid("not an object"))?;
        if root.get("format").and_then(Value::as_str) != Some(FORMAT) {
            return Err(invalid("format"));
        }
        match root.get("version").and_then(Value::as_u64) {
            Some(v) if v == u64::from(VERSION) => {}
            Some(v) if v > u64::from(VERSION) => return Err(CryptoError::NewerVersion(v)),
            _ => return Err(invalid("unsupported version")),
        }
        let wrap_bytes = MIN_SEALED_BYTES + KEY_BYTES;
        Ok(Self {
            passphrase: parse_kek(root, "passphrase", wrap_bytes)?,
            recovery: parse_kek(root, "recovery", wrap_bytes)?,
            canary: hex_field(root, "canary", MIN_SEALED_BYTES + FORMAT.len())?,
        })
    }

    /// Masterkey aus dem, was der Nutzer eingibt: Recovery-Code, wenn es so aussieht, sonst oder wenn
    /// der nicht passt, Passphrase. Rechnet PBKDF2, also nicht auf einem async-Thread.
    pub fn unlock_with(&self, secret: &str) -> Result<Vec<u8>, CryptoError> {
        if normalize_recovery_code(secret).is_some() {
            if let Ok(key) = self.unlock_with_recovery_code(secret) {
                return Ok(key);
            }
        }
        self.unlock_with_passphrase(secret)
    }

    /// Masterkey per Passphrase.
    pub fn unlock_with_passphrase(&self, passphrase: &str) -> Result<Vec<u8>, CryptoError> {
        self.unlock(&self.passphrase, passphrase, WRAP_PASSPHRASE)
    }

    /// Masterkey per Recovery-Code in beliebiger Eingabeform.
    pub fn unlock_with_recovery_code(&self, input: &str) -> Result<Vec<u8>, CryptoError> {
        let code =
            normalize_recovery_code(input).ok_or_else(|| error("invalid recovery code format"))?;
        self.unlock(&self.recovery, &code, WRAP_RECOVERY)
    }

    /// Fehler, wenn `master_key` nicht mehr zu diesem Marker passt. Vor jedem Schreiben.
    pub fn verify(&self, master_key: &[u8]) -> Result<(), CryptoError> {
        if open(master_key, CANARY, &self.canary)? != FORMAT.as_bytes() {
            return Err(error("canary text mismatch"));
        }
        Ok(())
    }

    fn unlock(&self, wrapped: &Kek, secret: &str, context: &str) -> Result<Vec<u8>, CryptoError> {
        let master_key = open(
            &kek(secret, &wrapped.salt, wrapped.iterations),
            context,
            &wrapped.wrap,
        )?;
        self.verify(&master_key)?;
        Ok(master_key)
    }
}

fn invalid(why: &str) -> CryptoError {
    error(format!("invalid e2ee.json: {why}"))
}

fn parse_kek(root: &Map<String, Value>, name: &str, wrap_bytes: usize) -> Result<Kek, CryptoError> {
    let kek = root
        .get(name)
        .and_then(Value::as_object)
        .ok_or_else(|| invalid(name))?;
    let iterations = kek
        .get("iterations")
        .and_then(Value::as_u64)
        .filter(|n| (u64::from(MIN_ITERATIONS)..=MAX_ITERATIONS).contains(n))
        .ok_or_else(|| invalid(&format!("{name} iterations")))?;
    Ok(Kek {
        salt: hex_field(kek, "salt", SALT_BYTES)?,
        iterations: iterations as u32,
        wrap: hex_field(kek, "wrap", wrap_bytes)?,
    })
}

fn hex_field(obj: &Map<String, Value>, name: &str, size: usize) -> Result<Vec<u8>, CryptoError> {
    let text = obj
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(name))?;
    let bytes = hex::decode(text).map_err(|_| invalid(&format!("{name} not hex")))?;
    if bytes.len() != size {
        return Err(invalid(&format!(
            "{name} has {} bytes, expected {size}",
            bytes.len()
        )));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    const VECTORS: &str = include_str!("../testdata/e2ee-vectors.json");
    /// Gleicher Wert in `E2eeCryptoTest.kt` der Android-App. Ändert sich das Format, beide Kopien
    /// mit `make_vectors.py` aus project-docs neu erzeugen.
    const VECTORS_SHA256: &str = "a58b2ad7fd72d20c87a34458614a21a43b3fef18b0ff7120e42049e4994ee44f";

    fn vectors() -> Value {
        serde_json::from_str(VECTORS).unwrap()
    }

    fn list<'a>(v: &'a Value, name: &str) -> &'a Vec<Value> {
        v[name].as_array().unwrap()
    }

    fn s<'a>(v: &'a Value, name: &str) -> &'a str {
        v[name].as_str().unwrap()
    }

    fn h(v: &Value, name: &str) -> Vec<u8> {
        hex::decode(s(v, name)).unwrap()
    }

    #[test]
    fn fixture_matches_the_android_copy() {
        assert_eq!(
            hex::encode(Sha256::digest(VECTORS.as_bytes())),
            VECTORS_SHA256
        );
    }

    #[test]
    fn kek_matches_the_vectors_nfd_and_nfc_alike() {
        for v in list(&vectors(), "kdf") {
            let key = kek(
                s(v, "secret"),
                &h(v, "salt"),
                v["iterations"].as_u64().unwrap() as u32,
            );
            assert_eq!(hex::encode(key), s(v, "key"), "{}", s(v, "secret"));
        }
    }

    #[test]
    fn recovery_input_normalizes_like_the_vectors() {
        let all = vectors();
        for v in list(&all, "recoveryInputs") {
            assert_eq!(
                normalize_recovery_code(s(v, "input")).as_deref(),
                v["canonical"].as_str(),
                "{}",
                s(v, "input")
            );
        }
        for v in list(&all, "recoveryCodes") {
            let shown = recovery_code(&h(v, "random").try_into().unwrap());
            assert_eq!(shown.len(), 29, "{shown}");
            assert!(shown.split('-').all(|group| group.len() == 4), "{shown}");
            assert_eq!(
                normalize_recovery_code(&shown).as_deref(),
                Some(s(v, "code"))
            );
        }
    }

    #[test]
    fn note_context_is_the_lower_case_id() {
        for v in list(&vectors(), "noteContexts") {
            assert_eq!(note_context(s(v, "id")), s(v, "context"));
        }
    }

    #[test]
    fn containers_seal_and_open_byte_for_byte() {
        for v in list(&vectors(), "containers") {
            let nonce: [u8; NONCE_BYTES] = h(v, "nonce").try_into().unwrap();
            let sealed =
                seal_with_nonce(&h(v, "key"), s(v, "context"), &h(v, "plaintext"), &nonce).unwrap();
            assert_eq!(hex::encode(sealed), s(v, "sealed"), "{}", s(v, "context"));
            assert_eq!(
                open(&h(v, "key"), s(v, "context"), &h(v, "sealed")).unwrap(),
                h(v, "plaintext")
            );
        }
    }

    #[test]
    fn seal_uses_a_fresh_nonce_every_time() {
        let key = [7; KEY_BYTES];
        let (a, b) = (
            seal(&key, FOLDERS, b"[]").unwrap(),
            seal(&key, FOLDERS, b"[]").unwrap(),
        );
        assert_ne!(a[5..HEADER_BYTES], b[5..HEADER_BYTES]);
        assert_eq!(open(&key, FOLDERS, &a).unwrap(), b"[]");
        assert_eq!(open(&key, FOLDERS, &b).unwrap(), b"[]");
    }

    #[test]
    fn tampered_containers_do_not_open() {
        let all = vectors();
        let note = &list(&all, "containers")[0];
        let (key, context, sealed) = (h(note, "key"), s(note, "context"), h(note, "sealed"));
        let flipped = |i: usize| {
            let mut b = sealed.clone();
            b[i] ^= 1;
            b
        };
        let mut other_key = key.clone();
        other_key[0] ^= 1;
        let mut version_two = sealed.clone();
        version_two[4] = 2;
        let cases: Vec<(&str, Result<Vec<u8>, CryptoError>)> = vec![
            ("other context", open(&key, "note:other", &sealed)),
            ("folders context", open(&key, FOLDERS, &sealed)),
            ("wrong key", open(&other_key, context, &sealed)),
            (
                "last byte cut",
                open(&key, context, &sealed[..sealed.len() - 1]),
            ),
            (
                "shorter than header and tag",
                open(&key, context, &sealed[..MIN_SEALED_BYTES - 1]),
            ),
            ("empty", open(&key, context, &[])),
            ("magic", open(&key, context, &flipped(0))),
            ("version byte", open(&key, context, &version_two)),
            ("nonce", open(&key, context, &flipped(5))),
            (
                "ciphertext",
                open(&key, context, &flipped(sealed.len() / 2)),
            ),
            ("tag", open(&key, context, &flipped(sealed.len() - 1))),
        ];
        for (name, result) in cases {
            assert!(result.is_err(), "{name}");
        }
    }

    #[test]
    fn marker_unlocks_with_nfd_passphrase_and_sloppy_recovery_code() {
        let all = vectors();
        let case = &all["marker"];
        let marker = Marker::parse(&case["json"].to_string()).unwrap();
        let master_key = h(case, "masterKey");

        assert_eq!(
            marker
                .unlock_with_passphrase(s(case, "passphrase"))
                .unwrap(),
            master_key
        );
        assert_eq!(
            marker
                .unlock_with_recovery_code(s(case, "recoveryInput"))
                .unwrap(),
            master_key
        );
        marker.verify(&master_key).unwrap();

        assert!(marker.unlock_with_passphrase("Grüße aus Köln").is_err());
        assert!(marker
            .unlock_with_recovery_code("000000000000000000000000")
            .is_err());
        assert!(marker.unlock_with_recovery_code("ABCD-EFGH").is_err());
        assert!(marker.verify(&[0; KEY_BYTES]).is_err());
    }

    #[test]
    fn a_marker_from_fixed_values_is_the_one_from_the_vectors() {
        let all = vectors();
        let case = &all["marker"];
        let mut expected = case["json"].clone();
        // Gehört nicht zum Format, die Vektoren prüfen damit nur die Leser.
        expected.as_object_mut().unwrap().remove("createdBy");
        let salt = s(&expected["recovery"], "salt").to_lowercase();
        expected["recovery"]["salt"] = salt.into();

        let nonce = |sealed: Vec<u8>| sealed[5..HEADER_BYTES].try_into().unwrap();
        let made = Marker::create_with(
            &h(case, "masterKey").try_into().unwrap(),
            s(case, "passphrase"),
            s(case, "recoveryInput"),
            ["passphrase", "recovery"].map(|k| h(&expected[k], "salt").try_into().unwrap()),
            [
                nonce(h(&expected["passphrase"], "wrap")),
                nonce(h(&expected["recovery"], "wrap")),
                nonce(h(&expected, "canary")),
            ],
        )
        .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&made).unwrap(), expected);
    }

    #[test]
    fn a_new_marker_opens_with_its_own_secrets_only() {
        let key = generate_master_key().unwrap();
        let code = generate_recovery_code().unwrap();
        // „ü" zerlegt, wie es ein Mac tippt.
        let json = Marker::create(&key, "Gru\u{308}n 🔐 ", &code).unwrap();
        // Daran erkennen Desktop ab 0.15.0 und Android ab 2.20.0 den Ordner.
        assert!(json.contains("\"simple-notes-e2ee\""));
        assert!(!json.contains(&hex::encode(key)));

        let marker = Marker::parse(&json).unwrap();
        marker.verify(&key).unwrap();
        for secret in ["Gr\u{fc}n 🔐 ", &code.to_lowercase().replace('-', " ")] {
            assert_eq!(marker.unlock_with(secret).unwrap(), key, "{secret}");
        }
        // Ohne das Leerzeichen am Ende: Eine Passphrase wird nie zurechtgestutzt.
        assert!(marker.unlock_with("Gr\u{fc}n 🔐").is_err());

        for (passphrase, code) in [("", code.as_str()), ("Gr\u{fc}n", "ABCD-EFGH")] {
            assert!(Marker::create(&key, passphrase, code).is_err());
        }
    }

    #[test]
    fn nothing_random_repeats() {
        let key = generate_master_key().unwrap();
        assert_ne!(key, generate_master_key().unwrap());
        let code = generate_recovery_code().unwrap();
        assert_ne!(code, generate_recovery_code().unwrap());

        let made = || {
            let json = Marker::create(&key, "same passphrase", &code).unwrap();
            let marker = Marker::parse(&json).unwrap();
            let sealed = [marker.passphrase.wrap, marker.recovery.wrap, marker.canary];
            let nonces = sealed.map(|b| b[5..HEADER_BYTES].to_vec());
            [marker.passphrase.salt, marker.recovery.salt]
                .into_iter()
                .chain(nonces)
                .collect::<Vec<_>>()
        };
        let mut all = [made(), made()].concat();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 10);
    }

    #[test]
    fn invalid_markers_are_refused_before_any_key_derivation() {
        for v in list(&vectors(), "invalidMarkers") {
            assert!(
                Marker::parse(&v["json"].to_string()).is_err(),
                "{}",
                s(v, "why")
            );
        }
        for text in ["", "[]", "{", "null", "<html>Login</html>"] {
            assert!(Marker::parse(text).is_err(), "{text}");
        }
        let version = |v: &str| {
            let json = format!(r#"{{"format":"simple-notes-e2ee","version":{v}}}"#);
            Marker::parse(&json).err().unwrap()
        };
        assert!(matches!(version("2"), CryptoError::NewerVersion(2)));
        assert!(matches!(version("0"), CryptoError::Invalid(_)));
        assert!(matches!(version("\"2\""), CryptoError::Invalid(_)));
    }
}
