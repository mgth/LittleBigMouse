//! Windows has one global positioning mode. Exact-size images preserve independent styles.
//!
//! The shell paints the image filed under slot `k` on another monitor than the one slot
//! `k`'s path names (`lbm_wallpaper::slots`): each screen's image is filed under the slot
//! painted on it, and the rollback writes every slot it touched back to what it held.
use crate::{desktop::ScreenWallpaper, wallpaper_job::image_file};
use std::path::Path;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub wallpaper: String,
}
pub trait Shell {
    fn outputs(&self) -> Result<Vec<Output>, String>;
    fn position(&self) -> Result<i32, String>;
    fn set_position(&self, position: i32) -> Result<(), String>;
    fn set_wallpaper(&self, id: &str, path: &str) -> Result<(), String>;
}
pub fn apply_with(
    shell: &impl Shell,
    screens: &[ScreenWallpaper],
    dir: &Path,
) -> Result<(), String> {
    if screens.is_empty() {
        return Ok(());
    }
    let outputs = shell.outputs()?;
    let position = shell.position()?;
    // `filing[j]`: the slot whose image the shell paints on `outputs[j]`.
    let primary = outputs.iter().position(|o| o.x == 0 && o.y == 0);
    let painted = lbm_wallpaper::slots::paint_order(primary, outputs.len());
    let mut filing = vec![0; outputs.len()];
    for (k, &j) in painted.iter().enumerate() {
        filing[j] = k;
    }
    // (the output the screen shows on, the slot it is filed under, the image).
    let mut planned: Vec<(&Output, &Output, String)> = Vec::new();
    for screen in screens {
        let matches: Vec<_> = outputs
            .iter()
            .filter(|o| f64::from(o.x) == screen.x && f64::from(o.y) == screen.y)
            .collect();
        if matches.len() != 1 {
            return Err("Wallpaper output is missing or ambiguous; reload the displays.".into());
        }
        let output = matches[0];
        if planned.iter().any(|(o, _, _)| o.id == output.id)
            || screen
                .expected_size
                .is_some_and(|size| size != (output.width, output.height))
        {
            return Err("Wallpaper output geometry changed; reload the displays.".into());
        }
        let fill = lbm_wallpaper::render::color(if screen.color.is_empty() {
            "#000000"
        } else {
            &screen.color
        })?;
        let image = if let Some(path) = &screen.image {
            lbm_wallpaper::render::decode(path)?
        } else {
            image::RgbaImage::from_pixel(1, 1, image::Rgba(fill))
        };
        let style = if screen.image.is_none() {
            lbm_store::wallpaper_settings::WallpaperStyle::Stretch
        } else {
            screen.style
        };
        let pixels = lbm_wallpaper::render::one(image, style, output.width, output.height, fill)?;
        let index = outputs
            .iter()
            .position(|o| std::ptr::eq(o, output))
            .expect("the output comes from this list");
        planned.push((
            output,
            &outputs[filing[index]],
            image_file(dir, &pixels)?.to_string_lossy().into_owned(),
        ));
    }
    // Tile and Span affect the whole desktop. A partial edit cannot silently alter others.
    let global = matches!(position, 1 | 5);
    if global && planned.len() != outputs.len() {
        return Err("Windows currently tiles or spans across the desktop. Configure every screen before applying independent wallpapers.".into());
    }
    if shell.outputs()? != outputs || shell.position()? != position {
        return Err("The desktop changed while preparing wallpapers. Try again.".into());
    }
    let result: Result<(), String> = (|| {
        if global {
            shell.set_position(2)?;
        }
        for (_, slot, path) in &planned {
            shell.set_wallpaper(&slot.id, path)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        let mut restored = true;
        // `wallpaper` is what the slot's own path held: write it back through that path.
        for (_, slot, _) in &planned {
            restored &= shell.set_wallpaper(&slot.id, &slot.wallpaper).is_ok();
        }
        if global {
            restored &= shell.set_position(position).is_ok();
        }
        return Err(format!(
            "{error} {}",
            if restored {
                "Previous Windows wallpapers were restored."
            } else {
                "Some screens could not be restored; check the desktop."
            }
        ));
    }
    Ok(())
}
/// The outputs of the desktop out of the shell's raw list, or a refusal.
///
/// `IDesktopWallpaper` lists every monitor it remembers, attached or not, and an entry it
/// only remembers fails its lookups: on a Windows 11 26100 machine with two monitors, six
/// entries, four of them answering `GetMonitorRECT` with `E_FAIL`, one of those under an
/// empty path. Taking any failed lookup for a failure of the whole read left such a machine
/// without a way to set a wallpaper at all.
///
/// `reads` is the list in the shell's order, a failed lookup kept as
/// [`SlotRead::Unknown`](lbm_wallpaper::slots::SlotRead); `active_monitors` is the desktop's
/// monitor count (`SM_CMONITORS`). The count tells the two kinds of failure apart
/// (`lbm_wallpaper::slots::plan`, as the reader does): when every monitor of the desktop
/// was read, the entries that failed are not on it and drop out. Otherwise one of them may
/// be a monitor of the desktop, and nothing is answered: `apply_with` would match screens
/// against a list with a monitor missing, and its rollback could not put back what it
/// never read.
pub fn outputs_from(
    reads: &[lbm_wallpaper::slots::SlotRead],
    active_monitors: usize,
) -> Result<Vec<Output>, String> {
    use lbm_wallpaper::slots::SlotRead;
    match lbm_wallpaper::slots::plan(reads, active_monitors) {
        Some(plan) if plan.complete => {}
        Some(_) => return Err("A monitor of the desktop could not be read. Try again.".into()),
        None => {
            return Err(
                "The desktop's monitor list does not match its monitor count. Try again.".into(),
            )
        }
    }
    reads
        .iter()
        .filter_map(|read| match read {
            SlotRead::Active(slot) => Some(slot),
            SlotRead::Inactive | SlotRead::Unknown => None,
        })
        .map(|slot| {
            // The rollback writes this back: without it a failed write could not be undone.
            let wallpaper = slot.image.clone().ok_or_else(|| {
                String::from("The current wallpaper of a monitor could not be read. Try again.")
            })?;
            let rect = slot.rect;
            Ok(Output {
                id: slot.path.clone(),
                x: rect.left,
                y: rect.top,
                width: rect.right.abs_diff(rect.left),
                height: rect.bottom.abs_diff(rect.top),
                wallpaper,
            })
        })
        .collect()
}
#[cfg(windows)]
mod native {
    use super::*;
    use lbm_wallpaper::slots::{SlotRead, SlotRect};
    use windows::{
        core::PCWSTR,
        Win32::{
            System::Com::{
                CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
                COINIT_APARTMENTTHREADED,
            },
            UI::{
                Shell::{DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION},
                WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS},
            },
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    struct Native(IDesktopWallpaper);
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    fn string(p: windows::core::PWSTR) -> Result<String, String> {
        if p.is_null() {
            return Ok(String::new());
        }
        unsafe {
            let result = p.to_string().map_err(|e| e.to_string());
            CoTaskMemFree(Some(p.0.cast()));
            result
        }
    }
    impl Native {
        /// One entry of the shell's list, a failed lookup kept as `Unknown` instead of
        /// failing the read: the list holds every monitor Windows remembers, and the ones
        /// it only remembers fail here (`outputs_from`).
        unsafe fn read(&self, index: u32) -> SlotRead {
            let Ok(id) = self
                .0
                .GetMonitorDevicePathAt(index)
                .map_err(|e| e.to_string())
                .and_then(string)
            else {
                return SlotRead::Unknown;
            };
            // An entry without a path cannot be written through, whatever it answers
            // (on the test machine `GetWallpaper` does answer for it).
            if id.is_empty() {
                return SlotRead::Unknown;
            }
            let w = wide(&id);
            // A detached monitor may also answer S_FALSE, a success for windows-rs, with
            // an empty rectangle: `from_parts` makes it Inactive.
            let Ok(r) = self.0.GetMonitorRECT(PCWSTR(w.as_ptr())) else {
                return SlotRead::Unknown;
            };
            let wallpaper = self
                .0
                .GetWallpaper(PCWSTR(w.as_ptr()))
                .map_err(|e| e.to_string())
                .and_then(string)
                .ok();
            let rect = SlotRect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            };
            SlotRead::from_parts(Some(id), Some(rect), wallpaper)
        }
    }
    impl Shell for Native {
        fn outputs(&self) -> Result<Vec<Output>, String> {
            unsafe {
                let mut reads = Vec::new();
                for i in 0..self
                    .0
                    .GetMonitorDevicePathCount()
                    .map_err(|e| e.to_string())?
                {
                    reads.push(self.read(i));
                }
                let monitors = usize::try_from(GetSystemMetrics(SM_CMONITORS)).unwrap_or(0);
                super::outputs_from(&reads, monitors)
            }
        }
        fn position(&self) -> Result<i32, String> {
            unsafe { self.0.GetPosition().map(|p| p.0).map_err(|e| e.to_string()) }
        }
        fn set_position(&self, p: i32) -> Result<(), String> {
            unsafe {
                self.0
                    .SetPosition(DESKTOP_WALLPAPER_POSITION(p))
                    .map_err(|e| e.to_string())
            }
        }
        fn set_wallpaper(&self, id: &str, path: &str) -> Result<(), String> {
            if id.contains('\0') || path.contains('\0') {
                return Err("A wallpaper path contains a NUL character.".into());
            }
            let id = wide(id);
            let path = wide(path);
            unsafe {
                self.0
                    .SetWallpaper(PCWSTR(id.as_ptr()), PCWSTR(path.as_ptr()))
                    .map_err(|e| e.to_string())
            }
        }
    }
    /// The interface and the apartment it lives in, **in that order**: fields drop in
    /// declaration order, so the interface is released before `CoUninitialize`. This was
    /// a tuple `(Apartment, Native)`, which `supported()` dropped as a temporary — apartment
    /// first, then a `Release` into a COM object whose apartment was already torn down:
    /// undefined behaviour, and a plausible source of the intermittent access violations
    /// the Windows test run of `api.rs` died of.
    struct Connection {
        shell: Native,
        _apartment: Apartment,
    }
    fn connect() -> Result<Connection, String> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(|e| e.to_string())?;
            // Only a successful initialisation is balanced by an uninitialisation.
            let apartment = Apartment;
            let shell =
                CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
            Ok(Connection {
                shell: Native(shell),
                _apartment: apartment,
            })
        }
    }
    pub fn supported() -> bool {
        connect().is_ok()
    }
    pub fn apply(screens: &[ScreenWallpaper]) -> Result<(), String> {
        let connection = connect()?;
        super::apply_with(&connection.shell, screens, &crate::wallpaper::output_dir())
    }
}
#[cfg(windows)]
pub use native::{apply, supported};
