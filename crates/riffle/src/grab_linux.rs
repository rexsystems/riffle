use super::OnKey;
use anyhow::{Context, Result, bail, ensure};
use winit::{
    raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
    window::Window,
};

pub enum Grab {
    X11(Box<X11>),
    Wayland(Box<wayland::Inhibit>),
}

impl Grab {
    /// The keys arrive at the window as usual, so `on_key` isn't needed.
    pub fn new(window: &Window, _: OnKey) -> Result<Self> {
        match (window.display_handle()?.as_raw(), window.window_handle()?.as_raw()) {
            (RawDisplayHandle::Xlib(d), RawWindowHandle::Xlib(w)) => {
                let xlib = x11_dl::xlib::Xlib::open()?;
                let display = d.display.context("no X11 connection")?.as_ptr().cast();
                Ok(Self::X11(Box::new(X11 { xlib, display, window: w.window, on: false })))
            }
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
                // SAFETY: both pointers belong to the window, which outlives us.
                let i = unsafe { wayland::Inhibit::new(d.display.as_ptr().cast(), w.surface.as_ptr().cast())? };
                Ok(Self::Wayland(Box::new(i)))
            }
            _ => bail!("unknown kind of window"),
        }
    }

    pub fn set(&mut self, on: bool) {
        let r = match self {
            Self::X11(x) => x.set(on),
            Self::Wayland(w) => w.set(on),
        };
        if let Err(e) = r {
            log::info!("holding the keyboard: {e:#}");
        }
    }
}

pub struct X11 {
    xlib: x11_dl::xlib::Xlib,
    /// winit's connection. Only the connection that holds the grab gets the
    /// keys, so it has to be the same one.
    display: *mut x11_dl::xlib::Display,
    window: std::ffi::c_ulong,
    on: bool,
}

impl X11 {
    fn set(&mut self, on: bool) -> Result<()> {
        use x11_dl::xlib::{CurrentTime, GrabModeAsync, GrabSuccess, True};
        if self.on == on {
            return Ok(());
        }
        // SAFETY: called on winit's thread while its window exists.
        unsafe {
            if on {
                let r = (self.xlib.XGrabKeyboard)(self.display, self.window, True, GrabModeAsync, GrabModeAsync, CurrentTime);
                (self.xlib.XFlush)(self.display);
                ensure!(r == GrabSuccess, "another program holds it");
            } else {
                (self.xlib.XUngrabKeyboard)(self.display, CurrentTime);
                (self.xlib.XFlush)(self.display);
            }
        }
        self.on = on;
        Ok(())
    }
}

mod wayland {
    use anyhow::{Context, Result, ensure};
    use wayland_client::{
        Connection, Dispatch, EventQueue, Proxy, QueueHandle,
        backend::{Backend, ObjectId},
        delegate_noop,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{wl_registry::WlRegistry, wl_seat::WlSeat, wl_surface::WlSurface},
    };
    use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as Manager,
        zwp_keyboard_shortcuts_inhibitor_v1::{Event, ZwpKeyboardShortcutsInhibitorV1 as Inhibitor},
    };

    struct State;

    /// Asks the desktop to pass its own shortcuts on to our window.
    pub struct Inhibit {
        connection: Connection,
        queue: EventQueue<State>,
        manager: Manager,
        seat: WlSeat,
        surface: WlSurface,
        now: Option<Inhibitor>,
    }

    impl Inhibit {
        /// # Safety
        /// Both have to be valid, and stay so for as long as this exists.
        pub unsafe fn new(display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void) -> Result<Self> {
            // SAFETY: passed on to the caller. The foreign backend doesn't close
            // winit's connection.
            let connection = Connection::from_backend(unsafe { Backend::from_foreign_display(display.cast()) });
            // SAFETY: as above; the interface is checked against the object.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast())? };
            let surface = WlSurface::from_id(&connection, id)?;
            let (globals, queue) = registry_queue_init::<State>(&connection)?;
            let handle = queue.handle();
            let manager = globals.bind(&handle, 1..=1, ()).context("this desktop doesn't offer to share its shortcuts")?;
            let seat = globals.bind(&handle, 1..=1, ())?;
            Ok(Self { connection, queue, manager, seat, surface, now: None })
        }

        pub fn set(&mut self, on: bool) -> Result<()> {
            if on && self.now.is_none() {
                ensure!(self.surface.is_alive(), "the window is gone");
                self.now = Some(self.manager.inhibit_shortcuts(&self.surface, &self.seat, &self.queue.handle(), ()));
            } else if !on && let Some(i) = self.now.take() {
                i.destroy();
            }
            self.queue.dispatch_pending(&mut State)?;
            Ok(self.connection.flush()?)
        }
    }

    impl Dispatch<WlRegistry, GlobalListContents> for State {
        fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<Inhibitor, ()> for State {
        fn event(_: &mut Self, _: &Inhibitor, e: Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            log::debug!("desktop shortcuts: {e:?}");
        }
    }

    delegate_noop!(State: ignore Manager);
    delegate_noop!(State: ignore WlSeat);
}
