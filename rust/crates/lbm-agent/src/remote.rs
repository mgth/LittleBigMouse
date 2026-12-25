//! Native Samsung WebSocket and Hisense VIDAA MQTT remotes. No foreign runtime.
mod hisense;
mod mqtt;
mod network;
mod samsung;
mod store;
use lbm_ipc::remote::{Action, Brand, Command, Macro, State};
use std::{collections::HashMap, path::PathBuf, time::Duration};
pub use store::Pairings;
use store::{Saved, Store};

pub struct Service {
    store: Store,
    samsung: HashMap<String, samsung::Client>,
    hisense: HashMap<String, mqtt::Client>,
    states: HashMap<String, State>,
}
impl Default for Service {
    fn default() -> Self {
        Self::new(lbm_store::lbm_paths::config_dir())
    }
}
impl Service {
    pub fn new(path: PathBuf) -> Self {
        Self {
            store: Store::new(path),
            samsung: HashMap::new(),
            hisense: HashMap::new(),
            states: HashMap::new(),
        }
    }
    pub async fn execute(&mut self, id: String, command: Command) -> Result<State, String> {
        let result = tokio::time::timeout(Duration::from_secs(55), self.inner(&id, command)).await;
        match result {
            Ok(r) => r,
            Err(_) => {
                self.samsung.remove(&id);
                self.hisense.remove(&id);
                Err("The remote timed out. Check its network connection and pairing.".into())
            }
        }
    }
    async fn inner(&mut self, id: &str, command: Command) -> Result<State, String> {
        let brand = command.brand;
        let mut c = self.store.get(id, brand)?;
        let state_key = format!("{id}/{brand:?}");
        let mut state = self.states.get(&state_key).cloned().unwrap_or_default();
        state.note = self.store.warning.clone();
        match command.action {
            Action::Info => {}
            Action::Connect => {
                if !c.public(brand).paired {
                    return Err("Pair this network remote first.".into());
                }
                if brand == Brand::Samsung {
                    let client = samsung::Client::connect(&mut c).await?;
                    self.store.save(id, brand, c)?;
                    self.samsung.insert(id.into(), client);
                } else {
                    self.ensure_hisense(id, &mut c).await?;
                }
                state.note = Some("Remote connection established.".into());
            }
            Action::Discover => {
                state.devices = network::discover(brand).await?;
                state.note = Some(
                    if state.devices.is_empty() {
                        "No device found. You can enter its IPv4 address manually."
                    } else {
                        "Select the device that belongs to this screen."
                    }
                    .into(),
                );
            }
            Action::Save {
                ip_address,
                mac_address,
                certificate_path,
                device_uuid,
                controller_mac,
            } => {
                let ip = network::address(&ip_address)?.to_string();
                let mac = if mac_address.trim().is_empty() {
                    String::new()
                } else {
                    network::mac(&mac_address)?
                };
                if c.ip_address != ip {
                    c.token.clear();
                    c.client_id.clear();
                    c.access_token.clear();
                    c.refresh_token.clear();
                    c.legacy_authorized = false;
                    c.controller_mac_address.clear();
                    c.protocol_version = None;
                    c.certificate_fingerprint.clear();
                }
                c.ip_address = ip;
                c.mac_address = mac;
                c.device_uuid = device_uuid;
                if brand == Brand::Hisense {
                    c.client_certificate_path = self.certificate(&certificate_path)?;
                    c.controller_mac_address = network::chosen_controller(
                        network::controller_mac(&c.ip_address).await,
                        &controller_mac,
                    )?;
                }
                self.store.save(id, brand, c)?;
                self.samsung.remove(id);
                self.hisense.remove(id);
                state.note = Some("Address saved for this monitor.".into());
            }
            Action::Pair {
                ip_address,
                mac_address,
                pin,
            } if brand == Brand::Samsung => {
                // A new pairing on its own copy: without the token the TV may have revoked,
                // and the saved association stays until this one is accepted.
                let mut paired = c.clone();
                paired.token.clear();
                paired.certificate_fingerprint.clear();
                paired.ip_address = network::address(&ip_address)?.to_string();
                let (device, _, _) = network::probe(&paired.ip_address, brand).await?;
                paired.name = device.name;
                paired.mac_address = if device.mac_address.is_empty() {
                    mac_address
                } else {
                    device.mac_address
                };
                let client = samsung::Client::connect(&mut paired).await?;
                self.store.save(id, brand, paired)?;
                self.samsung.insert(id.into(), client);
                state.note = Some("Samsung paired with this monitor.".into());
                let _ = pin;
            }
            Action::RequestPin { .. } | Action::Pair { .. } => {
                if brand != Brand::Hisense {
                    return Err("This remote does not use a PIN.".into());
                }
                network::address(&c.ip_address)?;
                // The PIN belongs to the display the form shows, which must be the saved one.
                let (Action::RequestPin { ip_address } | Action::Pair { ip_address, .. }) =
                    &command.action
                else {
                    unreachable!("matched above");
                };
                if network::address(ip_address)?.to_string() != c.ip_address {
                    return Err("Save this address before pairing it.".into());
                }
                c.client_certificate_path = self.certificate(&c.client_certificate_path)?;
                let request = matches!(command.action, Action::RequestPin { .. });
                if request || !self.hisense.get(id).is_some_and(|client| client.alive()) {
                    if let Ok((d, protocol, brand)) =
                        network::probe(&c.ip_address, Brand::Hisense).await
                    {
                        c.name = d.name;
                        c.protocol_version = protocol;
                        c.brand = brand;
                        if !d.mac_address.is_empty() {
                            c.mac_address = d.mac_address;
                        }
                    } else if c.protocol_version.is_none() && id.starts_with("HEC002F") {
                        c.protocol_version = Some(2160);
                        c.brand = "his".into();
                    }
                    let client = hisense::begin(&mut c, request).await?;
                    self.hisense.insert(id.into(), client);
                }
                if let Action::Pair { pin, .. } = command.action {
                    hisense::pair(self.hisense.get(id).unwrap(), &mut c, &pin).await?;
                    state.note = Some("VIDAA paired with this monitor.".into());
                } else {
                    state.note =
                        Some("Enter the four-digit VIDAA PIN displayed on the screen.".into());
                }
                self.store.save(id, brand, c)?;
            }
            Action::Wake => {
                network::wake(&c.mac_address).await?;
                state.note = Some("Wake-on-LAN sent.".into());
            }
            Action::Macro { sequence } => {
                self.play(id, brand, &mut c, &sequence).await?;
                self.store.save(id, brand, c)?;
                state.note = Some("Macro sent.".into());
            }
            Action::RunMacro { id: macro_id } => {
                let m = c
                    .macros(brand)
                    .into_iter()
                    .find(|m| m.id == macro_id)
                    .ok_or("This macro no longer exists.")?;
                self.play(id, brand, &mut c, &m.sequence).await?;
                self.store.save(id, brand, c)?;
                state.note = Some(format!("Macro \"{}\" sent.", m.name));
            }
            Action::SaveMacro {
                id: macro_id,
                name,
                sequence,
            } => {
                let name = name.trim();
                if name.is_empty() || name.chars().count() > 64 {
                    return Err("Name the macro (at most 64 characters).".into());
                }
                sequence_steps(&sequence)?;
                c.adopt_legacy_macro(brand);
                // The source selector names the macros: two of one name would be two
                // choices nobody can tell apart (#870 review).
                if c.macros.iter().any(|saved| {
                    saved.id != macro_id && saved.name.trim().to_lowercase() == name.to_lowercase()
                }) {
                    return Err(format!("Another macro is already named \"{name}\"."));
                }
                let mut m = Macro {
                    id: macro_id,
                    name: name.into(),
                    sequence: sequence.trim().into(),
                };
                if m.id.is_empty() {
                    if c.macros.len() >= MAX_MACROS {
                        return Err(format!("A screen keeps at most {MAX_MACROS} macros."));
                    }
                    m.id = c.next_macro_id();
                    c.macros.push(m);
                } else {
                    let saved = c
                        .macros
                        .iter_mut()
                        .find(|saved| saved.id == m.id)
                        .ok_or("This macro no longer exists.")?;
                    *saved = m;
                }
                self.store.save(id, brand, c)?;
                state.note = Some("Macro saved.".into());
            }
            Action::DeleteMacro { id: macro_id } => {
                c.adopt_legacy_macro(brand);
                let before = c.macros.len();
                c.macros.retain(|m| m.id != macro_id);
                if c.macros.len() == before {
                    return Err("This macro no longer exists.".into());
                }
                // A switch must not play whatever macro takes the id next.
                c.source_macros.retain(|_, m| *m != macro_id);
                self.store.save(id, brand, c)?;
                state.note = Some("Macro deleted.".into());
            }
            Action::SetSourceMacro { source, macro_id } => {
                if source.is_empty() || source.len() > 512 {
                    return Err("Invalid source.".into());
                }
                c.adopt_legacy_macro(brand);
                match macro_id {
                    Some(macro_id) => {
                        if !c.macros.iter().any(|m| m.id == macro_id) {
                            return Err("This macro no longer exists.".into());
                        }
                        c.source_macros.insert(source, macro_id);
                    }
                    None => {
                        c.source_macros.remove(&source);
                    }
                }
                self.store.save(id, brand, c)?;
            }
            Action::Key { key } => {
                validate_key(&key)?;
                self.key(id, brand, &mut c, key).await?;
                self.store.save(id, brand, c)?;
            }
            action => {
                if brand != Brand::Hisense {
                    return Err("This command requires a VIDAA device.".into());
                }
                self.ensure_hisense(id, &mut c).await?;
                hisense::command(self.hisense.get(id).unwrap(), &c, action, &mut state).await?;
            }
        }
        state.samsung = self.store.get(id, Brand::Samsung)?.public(Brand::Samsung);
        state.hisense = self.store.get(id, Brand::Hisense)?.public(Brand::Hisense);
        self.states.insert(state_key, state.clone());
        Ok(state)
    }
    async fn play(
        &mut self,
        id: &str,
        brand: Brand,
        c: &mut Saved,
        sequence: &str,
    ) -> Result<(), String> {
        for (key, delay) in sequence_steps(sequence)? {
            self.key(id, brand, c, key).await?;
            tokio::time::sleep(delay).await;
        }
        Ok(())
    }
    /// The monitors with a remote and the sources its macros show, kept up to date while
    /// this service lives. Read now: what the state says of them must not wait for the first
    /// command. Unreadable, they stay unknown, and each command says why.
    pub fn pairings(&mut self) -> Pairings {
        if let Err(error) = self.store.read_pairings() {
            eprintln!("[lbm-agent] the network remotes could not be read: {error}");
        }
        self.store.pairings.clone()
    }
    /// Whether a remote of `brand` is paired with `monitor`.
    pub fn paired(&mut self, monitor: &str, brand: Brand) -> bool {
        self.store
            .get(monitor, brand)
            .is_ok_and(|c| c.paired(brand))
    }
    /// The macro that makes `monitor` show `source`, and the remote it is played on:
    /// Samsung's first, when both are paired and have one.
    pub fn source_macro(&mut self, monitor: &str, source: &str) -> Option<(Brand, Macro)> {
        [Brand::Samsung, Brand::Hisense]
            .into_iter()
            .find_map(|brand| {
                let c = self.store.get(monitor, brand).ok()?;
                if !c.paired(brand) {
                    return None;
                }
                let macro_id = c.source_macros.get(source)?;
                let m = c.macros(brand).into_iter().find(|m| &m.id == macro_id)?;
                Some((brand, m))
            })
    }
    async fn ensure_hisense(&mut self, id: &str, c: &mut Saved) -> Result<(), String> {
        if !self.hisense.get(id).is_some_and(|client| client.alive()) {
            let client = hisense::reopen(c).await?;
            // An association older than this check learns its device here.
            if c.certificate_fingerprint != client.fingerprint {
                c.certificate_fingerprint = client.fingerprint.clone();
                self.store.save(id, Brand::Hisense, c.clone())?;
            }
            self.hisense.insert(id.into(), client);
        }
        Ok(())
    }
    async fn key(
        &mut self,
        id: &str,
        brand: Brand,
        c: &mut Saved,
        key: String,
    ) -> Result<(), String> {
        validate_key(&key)?;
        if brand == Brand::Samsung {
            if !self
                .samsung
                .get(id)
                .is_some_and(|client| client.alive() && client.ip == c.ip_address)
            {
                let client = samsung::Client::connect(c).await?;
                self.samsung.insert(id.into(), client);
            }
            self.samsung.get(id).unwrap().key(key).await
        } else {
            self.ensure_hisense(id, c).await?;
            self.hisense
                .get(id)
                .unwrap()
                .publish(
                    &hisense::topic(c, "remote_service", "sendkey"),
                    hisense::key(&key),
                )
                .await
        }
    }
    fn certificate(&self, path: &str) -> Result<String, String> {
        if !path.trim().is_empty() {
            let path = if let Some(s) = path.strip_prefix("~/") {
                PathBuf::from(
                    std::env::var_os("HOME").ok_or("Cannot expand the certificate path.")?,
                )
                .join(s)
            } else {
                PathBuf::from(path)
            };
            if !path.is_file() {
                return Err("The VIDAA client certificate file does not exist.".into());
            }
            return Ok(path.to_string_lossy().into());
        }
        for name in ["vidaa-client.p12", "client_mobile_android.p12", "3R.p12"] {
            let p = self.store.directory().join(name);
            if p.is_file() {
                return Ok(p.to_string_lossy().into());
            }
        }
        Ok(String::new())
    }
}
fn validate_key(key: &str) -> Result<(), String> {
    if !key.starts_with("KEY_")
        || key.len() > 64
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        Err("Invalid remote key.".into())
    } else {
        Ok(())
    }
}
const MAX_MACROS: usize = 32;
const MAX_MACRO_KEYS: usize = 100;
const MAX_MACRO_TIME: Duration = Duration::from_secs(40);
/// The keys of a macro and the wait after each: `KEY_X` waits 150 ms, a number after a
/// key sets its wait in ms, and `KEY_X*n` presses it n times. Pressing an arrow more
/// often than the list is long pins the selection to that edge, whatever was selected.
fn sequence_steps(sequence: &str) -> Result<Vec<(String, Duration)>, String> {
    let mut steps: Vec<(String, Duration)> = vec![];
    for part in sequence
        .split([',', ';', '+', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(delay) = part.parse::<u64>() {
            if delay > 10000 {
                return Err("Macro delays must not exceed 10 seconds.".into());
            }
            steps.last_mut().ok_or("A delay must follow a key.")?.1 = Duration::from_millis(delay);
        } else {
            let (key, count) = match part.split_once('*') {
                Some((key, count)) => (
                    key.trim(),
                    count
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=MAX_MACRO_KEYS).contains(n))
                        .ok_or("Repeat a key 1 to 100 times: KEY_LEFT*8.")?,
                ),
                None => (part, 1),
            };
            let key = key.to_uppercase();
            validate_key(&key)?;
            if steps.len() + count > MAX_MACRO_KEYS {
                return Err(too_long());
            }
            steps.extend(std::iter::repeat_n(
                (key, Duration::from_millis(150)),
                count,
            ));
        }
    }
    if steps.is_empty() || steps.iter().map(|s| s.1).sum::<Duration>() > MAX_MACRO_TIME {
        return Err(too_long());
    }
    Ok(steps)
}
fn too_long() -> String {
    format!(
        "Use 1–{MAX_MACRO_KEYS} remote keys, taking at most {} seconds.",
        MAX_MACRO_TIME.as_secs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn service_with(brand: Brand, saved: Saved) -> (tempfile::TempDir, Service) {
        let dir = tempfile::tempdir().unwrap();
        let mut service = Service::new(dir.path().into());
        service.store.save("screen", brand, saved).unwrap();
        (dir, service)
    }
    #[tokio::test]
    async fn a_vidaa_pin_only_goes_to_the_saved_display() {
        let (_dir, mut service) = service_with(
            Brand::Hisense,
            Saved {
                ip_address: "192.0.2.1".into(),
                ..Default::default()
            },
        );
        for action in [
            Action::RequestPin {
                ip_address: "192.0.2.2".into(),
            },
            Action::Pair {
                ip_address: "192.0.2.2".into(),
                mac_address: String::new(),
                pin: "1234".into(),
            },
        ] {
            let command = Command {
                brand: Brand::Hisense,
                action,
            };
            let error = service.inner("screen", command).await.err().unwrap();
            assert!(error.contains("Save this address"), "{error}");
        }
    }
    #[tokio::test]
    async fn a_failed_samsung_pairing_keeps_the_saved_association() {
        let saved = Saved {
            ip_address: "192.0.2.1".into(),
            token: "still-valid".into(),
            certificate_fingerprint: "known".into(),
            ..Default::default()
        };
        let (_dir, mut service) = service_with(Brand::Samsung, saved);
        let command = Command {
            brand: Brand::Samsung,
            action: Action::Pair {
                // Nothing listens on the loopback's Samsung port.
                ip_address: "127.0.0.1".into(),
                mac_address: String::new(),
                pin: String::new(),
            },
        };
        assert!(service.inner("screen", command).await.is_err());
        let kept = service.store.get("screen", Brand::Samsung).unwrap();
        assert_eq!(kept.ip_address, "192.0.2.1");
        assert_eq!(kept.token, "still-valid");
        assert_eq!(kept.certificate_fingerprint, "known");
    }
    #[test]
    fn macros_are_bounded_and_preserve_per_key_delays() {
        let steps = sequence_steps("KEY_MENU,700,KEY_DOWN,KEY_ENTER").unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].1, Duration::from_millis(700));
        for invalid in [
            "",
            "700,KEY_UP",
            "KEY_UP,10001",
            "KEY UP",
            "KEY_UP,10000,KEY_DOWN,10000,KEY_UP,10000,KEY_DOWN,10000,KEY_UP",
            "KEY_LEFT*0",
            "KEY_LEFT*101",
            "KEY_LEFT*60,KEY_UP*41",
            "KEY_LEFT*x",
            "*3",
        ] {
            assert!(sequence_steps(invalid).is_err(), "{invalid}");
        }
    }
    #[test]
    fn a_repeated_key_is_pressed_that_many_times_and_the_delay_follows_the_last() {
        let steps = sequence_steps("KEY_SOURCE,1500,key_left * 3,400,KEY_ENTER").unwrap();
        let keys: Vec<&str> = steps.iter().map(|s| s.0.as_str()).collect();
        assert_eq!(
            keys,
            [
                "KEY_SOURCE",
                "KEY_LEFT",
                "KEY_LEFT",
                "KEY_LEFT",
                "KEY_ENTER"
            ]
        );
        assert_eq!(steps[1].1, Duration::from_millis(150));
        assert_eq!(steps[3].1, Duration::from_millis(400));
        assert_eq!(sequence_steps("KEY_LEFT*100").unwrap().len(), 100);
    }
    fn run(service: &mut Service, action: Action) -> Result<State, String> {
        let command = Command {
            brand: Brand::Samsung,
            action,
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(service.execute("screen".into(), command))
    }
    fn save(name: &str, sequence: &str) -> Action {
        Action::SaveMacro {
            id: String::new(),
            name: name.into(),
            sequence: sequence.into(),
        }
    }
    #[test]
    fn the_one_older_sequence_becomes_the_first_named_macro() {
        let (_dir, mut service) = service_with(
            Brand::Samsung,
            Saved {
                token: "t".into(),
                picture_macro: "KEY_MENU,KEY_DOWN".into(),
                ..Default::default()
            },
        );
        let state = run(&mut service, Action::Info).unwrap();
        assert_eq!(state.samsung.macros.len(), 1);
        assert_eq!(state.samsung.macros[0].name, "Macro 1");
        assert_eq!(state.samsung.r#macro, "KEY_MENU,KEY_DOWN");
        // Adding one keeps it, under the same id, and gives the new one the next.
        let state = run(&mut service, save("HDMI 1", "KEY_SOURCE,KEY_LEFT*8")).unwrap();
        let ids: Vec<&str> = state.samsung.macros.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["1", "2"]);
        let saved = service.store.get("screen", Brand::Samsung).unwrap();
        assert!(saved.picture_macro.is_empty());
    }
    #[test]
    fn macros_are_saved_replaced_and_deleted_with_the_sources_they_show() {
        let (_dir, mut service) = service_with(
            Brand::Samsung,
            Saved {
                token: "t".into(),
                ..Default::default()
            },
        );
        run(&mut service, save("HDMI", "KEY_SOURCE")).unwrap();
        run(&mut service, save("DP", "KEY_SOURCE,KEY_RIGHT")).unwrap();
        assert!(run(&mut service, save(" ", "KEY_SOURCE")).is_err());
        assert!(run(&mut service, save("Bad", "KEY UP")).is_err());
        run(
            &mut service,
            Action::SaveMacro {
                id: "1".into(),
                name: "HDMI 1".into(),
                sequence: "KEY_SOURCE,KEY_LEFT*8".into(),
            },
        )
        .unwrap();
        assert!(run(
            &mut service,
            Action::SetSourceMacro {
                source: "laptop/HDMI".into(),
                macro_id: Some("9".into()),
            }
        )
        .is_err());
        for (source, macro_id) in [("laptop/HDMI", "1"), ("here/DP", "2")] {
            run(
                &mut service,
                Action::SetSourceMacro {
                    source: source.into(),
                    macro_id: Some(macro_id.into()),
                },
            )
            .unwrap();
        }
        let (brand, m) = service.source_macro("screen", "laptop/HDMI").unwrap();
        assert_eq!((brand, m.name.as_str()), (Brand::Samsung, "HDMI 1"));
        assert_eq!(m.sequence, "KEY_SOURCE,KEY_LEFT*8");
        let state = run(&mut service, Action::DeleteMacro { id: "1".into() }).unwrap();
        assert_eq!(state.samsung.macros.len(), 1);
        assert!(!state.samsung.source_macros.contains_key("laptop/HDMI"));
        assert!(service.source_macro("screen", "laptop/HDMI").is_none());
        assert!(service.source_macro("screen", "here/DP").is_some());
        // A new macro never takes the id of a deleted one still held somewhere.
        let state = run(&mut service, save("HDMI again", "KEY_SOURCE")).unwrap();
        assert_eq!(state.samsung.macros.last().unwrap().id, "3");
    }
    #[test]
    fn a_deleted_macro_id_is_never_given_again_even_after_a_restart() {
        let (dir, mut service) = service_with(
            Brand::Samsung,
            Saved {
                token: "t".into(),
                ..Default::default()
            },
        );
        run(&mut service, save("HDMI", "KEY_SOURCE")).unwrap();
        run(&mut service, save("DP", "KEY_SOURCE")).unwrap();
        // The highest id goes, then the sole one left: nothing left says the ids given.
        run(&mut service, Action::DeleteMacro { id: "2".into() }).unwrap();
        run(&mut service, Action::DeleteMacro { id: "1".into() }).unwrap();
        // Read again from the file, as after a restart.
        let mut service = Service::new(dir.path().into());
        let state = run(&mut service, save("HDMI", "KEY_SOURCE")).unwrap();
        assert_eq!(state.samsung.macros[0].id, "3");
        // The ids held by a client from before are gone for good.
        assert!(run(&mut service, Action::DeleteMacro { id: "1".into() }).is_err());
        assert!(run(&mut service, Action::DeleteMacro { id: "2".into() }).is_err());
    }
    #[test]
    fn the_id_of_a_deleted_older_macro_is_never_given_again() {
        // An association older than the named macros: its one sequence is `Macro 1`.
        let (dir, mut service) = service_with(
            Brand::Samsung,
            Saved {
                token: "t".into(),
                picture_macro: "KEY_SOURCE".into(),
                ..Default::default()
            },
        );
        run(&mut service, Action::DeleteMacro { id: "1".into() }).unwrap();
        let mut service = Service::new(dir.path().into());
        let state = run(&mut service, save("HDMI", "KEY_SOURCE")).unwrap();
        assert_eq!(state.samsung.macros[0].id, "2");
        assert!(run(&mut service, Action::DeleteMacro { id: "1".into() }).is_err());
    }
    #[test]
    fn two_macros_of_one_remote_never_share_a_name() {
        let (_dir, mut service) = service_with(
            Brand::Samsung,
            Saved {
                token: "t".into(),
                ..Default::default()
            },
        );
        run(&mut service, save("HDMI", "KEY_SOURCE")).unwrap();
        run(&mut service, save("DP", "KEY_SOURCE")).unwrap();
        assert!(run(&mut service, save(" hdmi ", "KEY_SOURCE")).is_err());
        let rename = |id: &str, name: &str| Action::SaveMacro {
            id: id.into(),
            name: name.into(),
            sequence: "KEY_SOURCE".into(),
        };
        assert!(run(&mut service, rename("2", "HDMI")).is_err());
        // A macro keeps its own name when saved again.
        run(&mut service, rename("1", "HDMI")).unwrap();
    }
    #[test]
    fn an_unpaired_remote_plays_no_source_macro() {
        let mut source_macros = std::collections::BTreeMap::new();
        source_macros.insert("laptop/HDMI".to_string(), "1".to_string());
        let (_dir, mut service) = service_with(
            Brand::Samsung,
            Saved {
                macros: vec![Macro {
                    id: "1".into(),
                    name: "HDMI".into(),
                    sequence: "KEY_SOURCE".into(),
                }],
                source_macros,
                ..Default::default()
            },
        );
        assert!(service.source_macro("screen", "laptop/HDMI").is_none());
    }
}
