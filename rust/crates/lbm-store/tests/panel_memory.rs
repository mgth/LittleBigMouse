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
            keep_inputs_separate: false,
        },
    );
    memory.insert(
        DELL.to_owned(),
        PanelSettings {
            id: None,
            keep_inputs_separate: true,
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
            DELL: { "KeepInputsSeparate": true },
            G80SD: { "Id": "SAME035_H1AK500000" },
        })
    );
    assert_eq!(panel_memory::read(&store).unwrap(), memory());
}

#[test]
fn no_file_is_no_memory_and_a_broken_one_too() {
    let dir = temp_dir();
    let store = JsonLayoutStore::new(dir.path());
    assert!(panel_memory::read(&store).unwrap().is_empty());
    fs::write(dir.path().join("panels.json"), b"{ not json").unwrap();
    assert!(panel_memory::read(&store).unwrap().is_empty());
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
