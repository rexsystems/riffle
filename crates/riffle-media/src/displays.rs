//! Screens the host can offer.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Display {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[cfg(target_os = "linux")]
pub(crate) fn list_x11() -> anyhow::Result<Vec<Display>> {
    use x11rb::{connection::Connection, protocol::randr::ConnectionExt as _, protocol::xproto::ConnectionExt as _};
    let (c, screen) = x11rb::connect(None)?;
    let root = c.setup().roots[screen].root;
    let monitors = c.randr_get_monitors(root, true)?.reply()?.monitors;
    let mut all = vec![];
    for m in monitors {
        let name = c.get_atom_name(m.name)?.reply()?.name;
        all.push((
            !m.primary,
            Display {
                name: String::from_utf8_lossy(&name).into_owned(),
                x: m.x.into(),
                y: m.y.into(),
                width: m.width.into(),
                height: m.height.into(),
            },
        ));
    }
    // Screen 0 is the main one, like on Windows.
    all.sort_by_key(|(secondary, d)| (*secondary, d.x, d.y));
    Ok(all.into_iter().map(|(_, d)| d).collect())
}

/// Screens to choose from. Empty when the system asks the user itself, as
/// Wayland does.
#[cfg(target_os = "linux")]
pub fn list() -> Vec<Display> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
        return vec![];
    }
    list_x11().unwrap_or_default()
}

/// In the order desktop duplication counts them.
#[cfg(windows)]
pub fn list() -> Vec<Display> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    let mut all = vec![];
    // SAFETY: plain COM calls; every object is released on drop. Capture uses
    // the first adapter, so only its outputs count.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return all };
        let Ok(adapter) = factory.EnumAdapters1(0) else { return all };
        for i in 0.. {
            let Ok(output) = adapter.EnumOutputs(i) else { break };
            let Ok(d) = output.GetDesc() else { break };
            let r = d.DesktopCoordinates;
            let name = String::from_utf16_lossy(&d.DeviceName);
            all.push(Display {
                name: name.trim_end_matches('\0').trim_start_matches(r"\\.\").to_string(),
                x: r.left,
                y: r.top,
                width: (r.right - r.left) as u32,
                height: (r.bottom - r.top) as u32,
            });
        }
    }
    all
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn list() -> Vec<Display> {
    vec![]
}
