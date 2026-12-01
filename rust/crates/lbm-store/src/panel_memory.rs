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
    Ok(store
        .read_panels()?
        .into_iter()
        .map(|(key, dto)| {
            let settings = PanelSettings {
                id: dto.id.filter(|id| !id.is_empty()),
                keep_inputs_separate: dto.keep_inputs_separate.unwrap_or(false),
            };
            (key, settings)
        })
        .filter(|(_, settings)| !settings.is_empty())
        .collect())
}

/// Stores `memory` in place of what the store holds. The members of a panel this
/// version does not know are kept; a panel `memory` no longer has is dropped.
pub fn write<S: LayoutStore>(store: &S, memory: &PanelMemory) -> io::Result<()> {
    let mut stored = store.read_panels().unwrap_or_default();
    let panels: IndexMap<String, PanelDto> = memory
        .iter()
        .filter(|(_, settings)| !settings.is_empty())
        .map(|(key, settings)| {
            let mut dto = stored.swap_remove(key).unwrap_or_default();
            dto.id = settings.id.clone();
            dto.keep_inputs_separate = settings.keep_inputs_separate.then_some(true);
            (key.clone(), dto)
        })
        .collect();
    store.write_panels(&panels)
}
