//! Mouse motion straight from the X server.
//!
//! winit reports every motion twice on X11 while the pointer is grabbed: once
//! for the grab and once for its own subscription. A connection that doesn't
//! hold the grab gets each motion once, and isn't held up by drawing either.

use anyhow::{Context, Result, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xinput::{self, ConnectionExt as _, Device, EventMask, Fp3232, XIEventMask},
    },
};

/// Calls `moved` with unaccelerated motion while `on` is set.
pub fn start(on: Arc<AtomicBool>, moved: impl Fn(f64, f64) + Send + 'static) -> Result<()> {
    let (x, screen) = x11rb::connect(None)?;
    let version = x.xinput_xi_query_version(2, 2)?.reply().context("the X server has no XInput 2")?;
    ensure!((version.major_version, version.minor_version) >= (2, 1), "XInput is too old");
    let root = x.setup().roots[screen].root;
    let mask = EventMask { deviceid: Device::ALL_MASTER.into(), mask: vec![XIEventMask::RAW_MOTION] };
    x.xinput_xi_select_events(root, &[mask])?.check()?;
    thread::Builder::new().name("mouse".into()).spawn(move || {
        while let Ok(event) = x.wait_for_event() {
            if let (Event::XinputRawMotion(e), true) = (event, on.load(Relaxed)) {
                let (dx, dy) = delta(&e);
                if dx != 0.0 || dy != 0.0 {
                    moved(dx, dy);
                }
            }
        }
    })?;
    Ok(())
}

fn delta(e: &xinput::RawMotionEvent) -> (f64, f64) {
    let number = |f: &Fp3232| f.integral as f64 + f.frac as f64 / 4_294_967_296.0;
    let mut values = e.axisvalues_raw.iter();
    let mut out = [0.0; 2];
    // One bit per axis that has a value; the first two are x and y.
    let first = e.valuator_mask.first().copied().unwrap_or(0);
    for (i, o) in out.iter_mut().enumerate() {
        if first & (1 << i) != 0 {
            *o = values.next().map_or(0.0, number);
        }
    }
    (out[0], out[1])
}
