use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use lbm_ipc::remote::{Brand, Config, Macro};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

// Compatible with the old encrypted files, but Rust writes its own file so that
// a running older frontend cannot overwrite a newly paired Rust session.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct Saved {
    pub ip_address: String,
    pub mac_address: String,
    pub name: String,
    pub token: String,
    pub picture_macro: String,
    pub key_macro: String,
    pub controller_mac_address: String,
    pub device_uuid: String,
    pub client_certificate_path: String,
    pub client_certificate_password: String,
    pub protocol_version: Option<u32>,
    pub brand: String,
    pub client_id: String,
    pub mqtt_username: String,
    pub access_token: String,
    pub refresh_token: String,
    pub legacy_authorized: bool,
    /// SHA-256 of the device's certificate, remembered so that its secrets only ever go
    /// back to the same device.
    pub certificate_fingerprint: String,
    /// The named macros. An association older than them has its one sequence in
    /// `picture_macro` (Samsung) or `key_macro` (VIDAA) instead: see [`Saved::macros`].
    pub macros: Vec<Macro>,
    /// Layout source id → id of the macro that shows it.
    pub source_macros: BTreeMap<String, String>,
    /// The highest macro id ever given: a deleted macro's id is never given again, so a
    /// client still holding it cannot edit, play or assign another (#870 review).
    pub last_macro_id: u32,
}
impl Saved {
    pub fn paired(&self, brand: Brand) -> bool {
        match brand {
            Brand::Samsung => !self.token.is_empty(),
            Brand::Hisense => self.legacy_authorized || !self.access_token.is_empty(),
        }
    }
    fn legacy_macro(&self, brand: Brand) -> &str {
        match brand {
            Brand::Samsung => &self.picture_macro,
            Brand::Hisense => &self.key_macro,
        }
    }
    /// The macros, the one sequence of an older association as `Macro 1`.
    pub fn macros(&self, brand: Brand) -> Vec<Macro> {
        let legacy = self.legacy_macro(brand).trim();
        if self.macros.is_empty() && !legacy.is_empty() {
            return vec![Macro {
                id: "1".into(),
                name: "Macro 1".into(),
                sequence: legacy.into(),
            }];
        }
        self.macros.clone()
    }
    /// Moves an older association's sequence into `macros`, before they are changed, and
    /// counts the ids they hold as given: a macro deleted next takes no trace of its id
    /// with it, the adopted `Macro 1` included.
    pub fn adopt_legacy_macro(&mut self, brand: Brand) {
        self.macros = self.macros(brand);
        self.picture_macro.clear();
        self.key_macro.clear();
        let highest = self.macros.iter().filter_map(|m| m.id.parse().ok()).max();
        self.last_macro_id = self.last_macro_id.max(highest.unwrap_or(0));
    }
    /// An id no macro has had: one past the highest ever given. The macros must have been
    /// through [`Saved::adopt_legacy_macro`].
    pub fn next_macro_id(&mut self) -> String {
        self.last_macro_id = self.last_macro_id.saturating_add(1);
        self.last_macro_id.to_string()
    }
    pub fn public(&self, brand: Brand) -> Config {
        Config {
            ip_address: self.ip_address.clone(),
            mac_address: self.mac_address.clone(),
            name: if self.name.is_empty() {
                brand.label().into()
            } else {
                self.name.clone()
            },
            paired: self.paired(brand),
            certificate_path: self.client_certificate_path.clone(),
            device_uuid: self.device_uuid.clone(),
            controller_mac: self.controller_mac_address.clone(),
            r#macro: self
                .macros(brand)
                .first()
                .map(|m| m.sequence.clone())
                .unwrap_or_default(),
            macros: self.macros(brand),
            source_macros: self.source_macros.clone(),
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Data {
    samsung: BTreeMap<String, Saved>,
    hisense: BTreeMap<String, Saved>,
}
/// By monitor with a remote, the sources a macro of it shows.
type Paired = HashMap<String, HashSet<String>>;
impl Data {
    fn paired(&self) -> Paired {
        let mut paired = Paired::new();
        for (brand, saved) in [
            (Brand::Samsung, &self.samsung),
            (Brand::Hisense, &self.hisense),
        ] {
            for (monitor, c) in saved.iter().filter(|(_, c)| c.paired(brand)) {
                let macros = c.macros(brand);
                let shown = c
                    .source_macros
                    .iter()
                    .filter(|(_, id)| macros.iter().any(|m| m.id == **id))
                    .map(|(source, _)| source.clone());
                paired.entry(monitor.clone()).or_default().extend(shown);
            }
        }
        paired
    }
}
/// The monitors a network remote is paired with and the sources its macros show, kept up
/// to date by the [`Store`] and read without holding the service: one command on one
/// remote holds it for all of them.
#[derive(Clone, Default)]
pub struct Pairings(Arc<Mutex<Option<Paired>>>);
impl Pairings {
    /// Whether `monitor` has a remote, so may have a source macro. Yes as long as the
    /// associations have not been read: nothing says it has none.
    pub fn may_have_remote(&self, monitor: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_none_or(|paired| paired.contains_key(monitor))
    }
    /// Whether a remote of `monitor` has a macro that shows `source`. No as long as the
    /// associations have not been read: only what is known is offered.
    pub fn has_source_macro(&self, monitor: &str, source: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|paired| paired.get(monitor))
            .is_some_and(|sources| sources.contains(source))
    }
    fn set(&self, data: &Data) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(data.paired());
    }
}
pub struct Store {
    dir: PathBuf,
    data: Option<Data>,
    pub pairings: Pairings,
    pub warning: Option<String>,
}
impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            data: None,
            pairings: Pairings::default(),
            warning: None,
        }
    }
    pub fn directory(&self) -> &Path {
        &self.dir
    }
    /// Reads the associations, so that [`Self::pairings`] speaks for them.
    pub fn read_pairings(&mut self) -> Result<(), String> {
        self.load().map(|_| ())
    }
    fn load(&mut self) -> Result<&mut Data, String> {
        if self.data.is_none() {
            let file = self.dir.join("network-remotes.json");
            let mut data: Data = if file.exists() {
                serde_json::from_slice(&self.read(&file)?).map_err(|e| e.to_string())?
            } else {
                Data::default()
            };
            for (name, target) in [
                ("samsung-tizen.json", &mut data.samsung),
                ("hisense-vidaa.json", &mut data.hisense),
            ] {
                let file = self.dir.join(name);
                if file.exists() {
                    match self.read(&file).and_then(|bytes|serde_json::from_slice::<BTreeMap<String,Saved>>(&bytes).map_err(|e|e.to_string())) {
                        Ok(original) => for (id,config) in original { target.entry(id).or_insert(config); },
                        Err(_) => self.warning = Some(format!("The old {name} association could not be imported. You can pair this remote again here; the original file is preserved.")),
                    }
                }
            }
            self.pairings.set(&data);
            self.data = Some(data);
        }
        Ok(self.data.as_mut().unwrap())
    }
    pub fn get(&mut self, id: &str, brand: Brand) -> Result<Saved, String> {
        let d = self.load()?;
        Ok(match brand {
            Brand::Samsung => &d.samsung,
            Brand::Hisense => &d.hisense,
        }
        .get(id)
        .cloned()
        .unwrap_or_default())
    }
    pub fn save(&mut self, id: &str, brand: Brand, config: Saved) -> Result<(), String> {
        // Commit memory only after the encrypted file has reached disk.
        let mut data = self.load()?.clone();
        match brand {
            Brand::Samsung => &mut data.samsung,
            Brand::Hisense => &mut data.hisense,
        }
        .insert(id.into(), config);
        let bytes = serde_json::to_vec(&data).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let key = self.key(true)?;
        let mut nonce = [0; 12];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let encrypted = Aes256Gcm::new_from_slice(&key)
            .map_err(|_| "Invalid remote encryption key")?
            .encrypt(Nonce::from_slice(&nonce), bytes.as_ref())
            .map_err(|_| "Cannot encrypt remote settings")?;
        // C# stores nonce | tag | ciphertext; aes-gcm returns ciphertext | tag.
        let split = encrypted.len() - 16;
        let envelope = format!(
            "LBM1.aesgcm.{}",
            STANDARD.encode([&nonce[..], &encrypted[split..], &encrypted[..split]].concat())
        );
        let path = self.dir.join("network-remotes.json");
        let temporary = self
            .dir
            .join(format!("network-remotes.{}.tmp", std::process::id()));
        let mut file = private_options()
            .create_new(true)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        let result = (|| {
            file.write_all(envelope.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result.map_err(|e| e.to_string())?;
        self.pairings.set(&data);
        self.data = Some(data);
        Ok(())
    }
    fn read(&self, file: &Path) -> Result<Vec<u8>, String> {
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        if !text.starts_with("LBM1.") {
            return Ok(text.into_bytes());
        }
        if let Some(encoded) = text.strip_prefix("LBM1.dpapi.") {
            return read_dpapi(encoded);
        }
        let encoded = text
            .strip_prefix("LBM1.aesgcm.")
            .ok_or(UNAVAILABLE_FORMAT)?;
        let bytes = STANDARD
            .decode(encoded.trim())
            .map_err(|_| "Invalid encrypted remote settings")?;
        if bytes.len() < 28 {
            return Err("Truncated encrypted remote settings".into());
        }
        let key = self.key(false)?;
        let payload = [&bytes[28..], &bytes[12..28]].concat();
        Aes256Gcm::new_from_slice(&key)
            .map_err(|_| "Invalid encryption key")?
            .decrypt(Nonce::from_slice(&bytes[..12]), payload.as_ref())
            .map_err(|_| "Cannot decrypt the saved remote association; check secrets.key.".into())
    }
    fn key(&self, create: bool) -> Result<Vec<u8>, String> {
        let path = self.dir.join("secrets.key");
        if create && !path.exists() {
            let mut key = [0; 32];
            getrandom::fill(&mut key).map_err(|e| e.to_string())?;
            match private_options().create_new(true).open(&path) {
                Ok(mut file) => file
                    .write_all(STANDARD.encode(key).as_bytes())
                    .map_err(|e| e.to_string())?,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        let key = STANDARD
            .decode(
                std::fs::read_to_string(path)
                    .map_err(|e| e.to_string())?
                    .trim(),
            )
            .map_err(|_| "Unreadable remote encryption key")?;
        if key.len() != 32 {
            return Err("Invalid remote encryption key length".into());
        }
        Ok(key)
    }
}
const UNAVAILABLE_FORMAT: &str =
    "This pairing file uses an encryption format unavailable here. Pair this display again.";

#[cfg(windows)]
fn read_dpapi(encoded: &str) -> Result<Vec<u8>, String> {
    let protected = STANDARD
        .decode(encoded.trim())
        .map_err(|_| "Invalid encrypted remote settings")?;
    unprotect(&protected)
}
#[cfg(not(windows))]
fn read_dpapi(_: &str) -> Result<Vec<u8>, String> {
    Err(UNAVAILABLE_FORMAT.into())
}

/// What the C# frontend wrote on Windows: DPAPI, for the current user.
#[cfg(windows)]
fn unprotect(protected: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB},
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: protected.len() as u32,
        pbData: protected.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` borrows `protected` for the call, and the buffer Windows allocates
    // for `output` is copied, then released exactly once.
    unsafe {
        CryptUnprotectData(&input, None, None, None, None, 0, &mut output)
            .map_err(|e| format!("Cannot decrypt the saved remote association: {e}"))?;
        let plain = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData.cast()));
        Ok(plain)
    }
}

fn private_options() -> std::fs::OpenOptions {
    let mut o = std::fs::OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_pairings_follow_the_associations_without_the_store() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("samsung-tizen.json"),
            r#"{"OLD":{"Token":"t"},"ADDRESS":{"IpAddress":"192.0.2.1"}}"#,
        )
        .unwrap();
        let mut store = Store::new(dir.path().into());
        let pairings = store.pairings.clone();
        // Not read yet: any panel may have one.
        assert!(pairings.may_have_remote("NONE"));
        store.read_pairings().unwrap();
        assert!(pairings.may_have_remote("OLD"));
        assert!(!pairings.may_have_remote("NONE"));
        assert!(!pairings.may_have_remote("ADDRESS"), "an address alone");
        let paired = Saved {
            access_token: "t".into(),
            ..Default::default()
        };
        store.save("NEW", Brand::Hisense, paired.clone()).unwrap();
        assert!(pairings.may_have_remote("NEW"));
        // A source is shown by a macro its remote still has.
        assert!(!pairings.has_source_macro("NEW", "there"));
        let mut with_macro = paired;
        with_macro.source_macros.insert("there".into(), "7".into());
        store
            .save("NEW", Brand::Hisense, with_macro.clone())
            .unwrap();
        assert!(!pairings.has_source_macro("NEW", "there"), "deleted");
        with_macro.macros.push(Macro {
            id: "7".into(),
            name: "HDMI".into(),
            sequence: "KEY_SOURCE".into(),
        });
        store.save("NEW", Brand::Hisense, with_macro).unwrap();
        assert!(pairings.has_source_macro("NEW", "there"));
        assert!(!pairings.has_source_macro("NEW", "here"));
        assert!(!pairings.has_source_macro("OLD", "there"));
        store.save("NEW", Brand::Hisense, Saved::default()).unwrap();
        assert!(!pairings.may_have_remote("NEW"));
    }
    #[test]
    fn associations_are_encrypted_imported_and_never_exposed_in_public_state() {
        let dir = tempfile::tempdir().unwrap();
        let original =
            r#"{"SAM1":{"IpAddress":"192.168.1.20","Token":"original-token","Name":"Samsung"}}"#;
        std::fs::write(dir.path().join("samsung-tizen.json"), original).unwrap();
        let mut store = Store::new(dir.path().into());
        let config = store.get("SAM1", Brand::Samsung).unwrap();
        assert_eq!(config.token, "original-token");
        assert!(!serde_json::to_string(&config.public(Brand::Samsung))
            .unwrap()
            .contains("original-token"));
        store.save("SAM1", Brand::Samsung, config).unwrap();
        let encrypted = std::fs::read_to_string(dir.path().join("network-remotes.json")).unwrap();
        assert!(encrypted.starts_with("LBM1.aesgcm."));
        assert!(!encrypted.contains("original-token"));
        let mut reopened = Store::new(dir.path().into());
        assert_eq!(
            reopened.get("SAM1", Brand::Samsung).unwrap().token,
            "original-token"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("samsung-tizen.json")).unwrap(),
            original
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.path().join("secrets.key"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
    #[cfg(windows)]
    #[test]
    fn an_association_protected_by_this_windows_user_is_imported() {
        use windows::Win32::{
            Foundation::{LocalFree, HLOCAL},
            Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB},
        };
        let plain = br#"{"SAM1":{"IpAddress":"192.168.1.20","Token":"from-csharp"}}"#;
        let input = CRYPT_INTEGER_BLOB {
            cbData: plain.len() as u32,
            pbData: plain.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `unprotect`, with the output copied before it is released.
        let protected = unsafe {
            CryptProtectData(&input, None, None, None, None, 0, &mut output).unwrap();
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = LocalFree(HLOCAL(output.pbData.cast()));
            bytes
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("samsung-tizen.json"),
            format!("LBM1.dpapi.{}", STANDARD.encode(protected)),
        )
        .unwrap();
        let mut store = Store::new(dir.path().into());
        assert_eq!(
            store.get("SAM1", Brand::Samsung).unwrap().token,
            "from-csharp"
        );
        assert!(store.warning.is_none());
    }
    #[test]
    fn unreadable_legacy_file_can_be_repaired_without_overwriting_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hisense-vidaa.json");
        std::fs::write(&path, "LBM1.dpapi.unavailable").unwrap();
        let mut store = Store::new(dir.path().into());
        assert!(store
            .get("HEC1", Brand::Hisense)
            .unwrap()
            .access_token
            .is_empty());
        assert!(store.warning.is_some());
        store
            .save("HEC1", Brand::Hisense, Saved::default())
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "LBM1.dpapi.unavailable"
        );
    }
}
