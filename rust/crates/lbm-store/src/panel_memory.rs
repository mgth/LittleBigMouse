//! What is remembered of the panels shared with other machines
//! (`lbm_layout::model::PanelMemory`), to and from the store's [`PanelDto`]s.
//!
//! Read before the remotes are merged into a new layout, written when a rebuild learnt
//! a panel's id or the user chose to keep a panel's inputs apart (docs/multi-pc.md,
//! "Panel memory"). The JSON store keeps it in `panels.json`. The Windows registry has
//! nothing to import: 5.x merged no remote, and v6 writes only JSON.

use std::io;

use indexmap::IndexMap;
use lbm_layout::model::{PanelMemory, PanelSettings};

use crate::layout_dtos::PanelDto;
use crate::layout_store::LayoutStore;

/// The memory the store holds.
pub fn read<S: LayoutStore>(store: &S) -> io::Result<PanelMemory> {
    Ok(from_dtos(store.read_panels()?))
}

/// The memory these records say: a record this version finds nothing in is left out.
pub fn from_dtos(panels: impl IntoIterator<Item = (String, PanelDto)>) -> PanelMemory {
    panels
        .into_iter()
        .map(|(key, dto)| {
            let settings = PanelSettings {
                id: dto.id.filter(|id| !id.is_empty()),
                model: dto.model.filter(|model| !model.is_empty()),
                keep_inputs_separate: dto.keep_inputs_separate.unwrap_or(false),
                inputs: dto.inputs.unwrap_or_default(),
                seen_with: dto.seen_with.unwrap_or_default(),
            };
            (key, settings)
        })
        .filter(|(_, settings)| !settings.is_empty())
        .collect()
}

/// `memory` as records, `stored` the ones it replaces: their members this version does
/// not know are kept, and so is a record holding nothing else, which `memory` cannot
/// know of (written by a later version). What this version knows of a panel `memory`
/// no longer has is dropped.
pub fn to_dtos(
    memory: &PanelMemory,
    mut stored: IndexMap<String, PanelDto>,
) -> IndexMap<String, PanelDto> {
    let mut panels: IndexMap<String, PanelDto> = memory
        .iter()
        .filter(|(_, settings)| !settings.is_empty())
        .map(|(key, settings)| {
            let mut dto = stored.swap_remove(key).unwrap_or_default();
            dto.id = settings.id.clone();
            dto.model = settings.model.clone();
            dto.keep_inputs_separate = settings.keep_inputs_separate.then_some(true);
            dto.inputs = (!settings.inputs.is_empty()).then(|| settings.inputs.clone());
            dto.seen_with = (!settings.seen_with.is_empty()).then(|| settings.seen_with.clone());
            (key.clone(), dto)
        })
        .collect();
    for (key, dto) in stored {
        if !dto.extra.is_empty() {
            panels.insert(
                key,
                PanelDto {
                    extra: dto.extra,
                    ..PanelDto::default()
                },
            );
        }
    }
    panels
}

/// Stores `memory` in place of what the store holds ([`to_dtos`]). Nothing is written
/// when what the store holds cannot be read: the records `memory` does not know of
/// would be lost with it.
pub fn write<S: LayoutStore>(store: &S, memory: &PanelMemory) -> io::Result<()> {
    let stored = store.read_panels()?;
    store.write_panels(&to_dtos(memory, stored))
}
