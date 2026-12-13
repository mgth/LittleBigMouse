//! What is remembered of the panels shared with other machines, in the JSON store
//! (`panels.json`, docs/multi-pc.md, "Panel memory").

use std::fs;

use lbm_layout::model::{PanelMemory, PanelSettings};
use lbm_store::{panel_memory, JsonLayoutStore, LayoutStore};
use tempfile::TempDir;

const G80SD: &str = "SAM/13:Odyssey G80SD_H1AK500000";
const DELL: &str = "DEL4065_ABC123";

fn temp_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("lbm-panel-memory-tests")
        .tempdir()
        .unwrap()
}

fn memory() -> PanelMemory {
    let mut memory = PanelMemory::new();
    memory.insert(
        G80SD.to_owned(),
        PanelSettings {
            id: Some("SAME035_H1AK500000".to_owned()),
            model: Some("SAME035".to_owned()),
            keep_inputs_separate: false,
            inputs: Vec::new(),
            seen_with: vec!["SAME031_H1AK500000".to_owned()],
        },
    );
    memory.insert(
        DELL.to_owned(),
        PanelSettings {
            id: None,
            model: None,
            keep_inputs_separate: true,
            inputs: vec![DELL.to_owned()],
            seen_with: Vec::new(),
        },
    );
    memory
}

#[test]
fn the_memory_is_written_beside_the_models_and_read_back() {
    let dir = temp_dir();
    let store = JsonLayoutStore::new(dir.path());
    panel_memory::write(&store, &memory()).unwrap();

    let text = fs::read_to_string(dir.path().join("panels.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            DELL: { "KeepInputsSeparate": true, "Inputs": [DELL] },
            G80SD: {
                "Id": "SAME035_H1AK500000",
                "Model": "SAME035",
                "SeenWith": ["SAME031_H1AK500000"],
            },
        })
    );
    assert_eq!(panel_memory::read(&store).unwrap(), memory());
}

#[test]
fn no_file_is_no_memory() {
    let dir = temp_dir();
    let store = JsonLayoutStore::new(dir.path());
    assert!(panel_memory::read(&store).unwrap().is_empty());
}

/// A file that is there but cannot be read or parsed is not an empty memory: a write
/// over it would lose whatever it holds, the records of a later version among them
/// (#849 review). It is refused, and the file stays as it was.
#[test]
fn a_file_that_cannot_be_read_is_an_error_and_is_never_written_over() {
    let dir = temp_dir();
    let store = JsonLayoutStore::new(dir.path());
    let path = dir.path().join("panels.json");
    fs::write(&path, b"{ not json").unwrap();
    assert!(panel_memory::read(&store).is_err());
    assert!(panel_memory::write(&store, &memory()).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{ not json");

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(panel_memory::read(&store).is_err(), "a directory");
}

#[test]
fn a_forgotten_panel_is_dropped_and_unknown_members_stay() {
    let dir = temp_dir();
    let store = JsonLayoutStore::new(dir.path());
    fs::write(
        dir.path().join("panels.json"),
        format!(
            r#"{{ "{G80SD}": {{ "Id": "SAME031_H1AK500000", "Later": 3 }}, "GONE": {{ "Id": "X" }} }}"#
        ),
    )
    .unwrap();
    let mut memory = panel_memory::read(&store).unwrap();
    memory.remove("GONE");
    memory.get_mut(G80SD).unwrap().id = Some("SAME035_H1AK500000".to_owned());
    panel_memory::write(&store, &memory).unwrap();

    let panels = store.read_panels().unwrap();
    assert_eq!(panels.len(), 1);
    let dto = &panels[G80SD];
    assert_eq!(dto.id.as_deref(), Some("SAME035_H1AK500000"));
    assert_eq!(dto.extra.get("Later"), Some(&serde_json::json!(3)));
}

#[test]
fn a_record_of_members_this_version_does_not_know_outlives_a_write() {
    let dir = temp_dir();
    let store = JsonLayoutStore::new(dir.path());
    fs::write(
        dir.path().join("panels.json"),
        format!(r#"{{ "{G80SD}": {{ "Later": 3 }}, "{DELL}": {{ "Id": "X", "Later": 4 }} }}"#),
    )
    .unwrap();
    let mut memory = panel_memory::read(&store).unwrap();
    assert!(
        !memory.contains_key(G80SD),
        "nothing this version knows of it"
    );
    memory.remove(DELL);
    panel_memory::write(&store, &memory).unwrap();

    let panels = store.read_panels().unwrap();
    assert_eq!(
        panels[G80SD].extra.get("Later"),
        Some(&serde_json::json!(3))
    );
    let dell = &panels[DELL];
    assert_eq!(dell.id, None, "what this version knew of it is forgotten");
    assert_eq!(dell.extra.get("Later"), Some(&serde_json::json!(4)));
}
