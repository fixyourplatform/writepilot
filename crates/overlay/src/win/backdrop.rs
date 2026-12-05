//! The blur under the mirror panel: a Windows.UI.Composition host backdrop brush (what lies behind the
//! window, blurred by Windows as for its own transient surfaces) on sprites in the same composition tree as the
//! Direct2D picture, clipped to the panel or the separate inline text fragments. The
//! translucent tint and border are drawn by the picture above it.
//!
//! Windows 11 only: a desktop window gets host backdrop brushes through `DWMWA_USE_HOSTBACKDROPBRUSH` (build 22000).
//! Where enabling that or creating the visuals fails, the panel is the translucent tint alone.

use std::{cell::RefCell, sync::atomic::{AtomicUsize, Ordering}, time::{Duration, Instant}};
use windows::{
    System::DispatcherQueueController,
    UI::Composition::{
        CompositionRoundedRectangleGeometry, Compositor, ContainerVisual, SpriteVisual,
    },
    Win32::{
        Foundation::HWND,
        Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute},
        System::WinRT::{
            CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
            DispatcherQueueOptions,
        },
    },
    core::BOOL,
};
use windows_numerics::{Vector2, Vector3};

thread_local! {
    /// Windows.UI.Composition needs a dispatcher queue on the thread that makes the compositor; one per thread, kept
    /// for the thread's lifetime. Changes reach the screen when the thread returns to its message loop.
    static QUEUE: RefCell<Option<DispatcherQueueController>> = const { RefCell::new(None) };
}

static RETIRING: AtomicUsize = AtomicUsize::new(0);
struct Retired;
impl Retired {
    fn mark() -> Self { RETIRING.fetch_add(1, Ordering::AcqRel); Self }
}
impl Drop for Retired {
    fn drop(&mut self) { RETIRING.fetch_sub(1, Ordering::AcqRel); }
}

pub(super) fn shutdown_pending() -> bool { RETIRING.load(Ordering::Acquire) != 0 }

pub(super) fn ensure_queue() -> windows::core::Result<()> {
    QUEUE.with(|cell| {
        if cell.borrow().is_some() {
            return Ok(());
        }
        if shutdown_pending() {
            return Err(windows::core::Error::new(
                windows::core::HRESULT::from_win32(windows::Win32::Foundation::ERROR_BUSY.0),
                "a previous DispatcherQueue shutdown is still pending"));
        }
        let options = DispatcherQueueOptions {
            dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            // The overlay thread already entered its COM apartment (`run`).
            apartmentType: DQTAT_COM_NONE,
        };
        // SAFETY: plain call with a fully initialised options struct.
        let queue = unsafe { CreateDispatcherQueueController(options) }?;
        *cell.borrow_mut() = Some(queue);
        Ok(())
    })
}

/// State, windows and compositors have already been dropped by `serve`. Never
/// uninitialize this STA with a live queue, including an unsuccessful shutdown request.
pub(super) fn shutdown_queue(mut diagnostic: impl FnMut(&'static str)) {
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, MWMO_INPUTAVAILABLE,
        MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage, WM_QUIT};
    let Some(controller) = QUEUE.with(|cell| cell.borrow_mut().take()) else { return; };
    let started = Instant::now();
    let mut action = None;
    let mut retired = None;
    loop {
        let mut failed = false;
        if action.is_none() {
            match controller.ShutdownQueueAsync() {
                Ok(request) => action = Some(request),
                Err(_) => failed = true,
            }
        }
        if let Some(request) = action.as_ref() {
            match request.Status() {
                // AsyncStatus::Completed = 1. GetResults is called only after completion.
                Ok(status) if status.0 == 1 && request.GetResults().is_ok() => break,
                Ok(status) if status.0 == 0 => {},
                _ => { action = None; failed = true; },
            }
        }
        if retired.is_none() && (failed || started.elapsed() >= Duration::from_secs(2)) {
            retired = Some(Retired::mark());
            diagnostic(if failed { "DispatcherQueue shutdown failed; STA retained and layered fallback required" }
                else { "DispatcherQueue shutdown pending after 2000ms; STA retained and layered fallback required" });
        }
        // A timed-out retired STA remains responsive to queue rundown. Overlay::Drop
        // has its separate bounded join; new DComp queues fail into the existing fallback.
        for _ in 0..64 {
            let mut message = MSG::default();
            if !unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() { break; }
            if message.message != WM_QUIT {
                unsafe { let _ = TranslateMessage(&message); DispatchMessageW(&message); }
            }
        }
        let waited = unsafe { MsgWaitForMultipleObjectsEx(None, if failed { 50 } else { 16 }, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if waited == windows::Win32::Foundation::WAIT_FAILED { std::thread::sleep(Duration::from_millis(16)); }
    }
    drop(action);
    drop(controller);
    drop(retired);
}

#[cfg(test)]
mod rundown_tests {
    use super::*;

    #[test]
    fn current_thread_queue_shuts_down_before_the_same_sta_creates_the_next_queue() {
        const CHILD: &str = "WRITEPILOT_DISPATCHER_RUNDOWN_CHILD";
        const TEST: &str = "win::backdrop::rundown_tests::current_thread_queue_shuts_down_before_the_same_sta_creates_the_next_queue";
        if std::env::var_os(CHILD).is_none() {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture", "--test-threads=1"]).env(CHILD, "1").spawn().unwrap();
            let until = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(status) = child.try_wait().unwrap() { assert!(status.success(), "dispatcher rundown child failed: {status}"); return; }
                if Instant::now() >= until { let _ = child.kill(); let _ = child.wait(); panic!("dispatcher rundown child exceeded 20 seconds"); }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        std::thread::spawn(|| {
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap(); }
            for _ in 0..2 {
                ensure_queue().unwrap();
                let queue = QUEUE.with(|cell| cell.borrow().as_ref().unwrap().DispatcherQueue().unwrap());
                shutdown_queue(|reason| panic!("unexpected rundown diagnostic: {reason}"));
                let callback = windows::System::DispatcherQueueHandler::new(|| Ok(()));
                assert!(!queue.TryEnqueue(&callback).unwrap_or(false), "shutdown must reject new callbacks");
                drop(queue);
                assert!(!shutdown_pending());
            }
            unsafe { CoUninitialize(); }
        }).join().unwrap();
    }
}

/// Enable the DWM input before the composition target is created/published. Enabling it lazily while
/// the window is already visible can expose a black backdrop source for the first panel frame.
pub(super) fn enable_host(hwnd: HWND) -> windows::core::Result<()> {
    let on = BOOL(1);
    // SAFETY: our window; the attribute takes a BOOL of the given size.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            &on as *const BOOL as *const core::ffi::c_void,
            std::mem::size_of::<BOOL>() as u32,
        )
    }
}

/// The panel's place in the window: left, top, width, height and corner radius, pixels.
pub(crate) type Shape = (f32, f32, f32, f32, f32);

pub(crate) struct Backdrop {
    compositor: Compositor,
    parent: ContainerVisual,
    root: ContainerVisual,
    fragments: Vec<(SpriteVisual, CompositionRoundedRectangleGeometry)>,
    shown: Vec<Shape>,
}

impl Backdrop {
    pub fn create(compositor: &Compositor, parent: &ContainerVisual, weight: f32) -> windows::core::Result<Backdrop> {
        let root = compositor.CreateContainerVisual()?;
        root.SetIsVisible(false)?;
        root.SetOpacity(weight)?;
        // Both this container and the text sprite share the parent's compositor/commit and opacity animation.
        parent.Children()?.InsertAtBottom(&root)?;
        Ok(Backdrop { compositor: compositor.clone(), parent: parent.clone(), root, fragments: Vec::new(), shown: Vec::new() })
    }

    /// Under each fragment, or hidden with an empty slice. Reuse sprites while text streams; all fragments share
    /// the root's fade, including ones added midway through it. Unchanged shapes cost nothing.
    pub fn place(&mut self, shapes: &[Shape]) -> windows::core::Result<()> {
        if self.shown == shapes {
            return Ok(());
        }
        while self.fragments.len() < shapes.len() {
            let sprite = self.compositor.CreateSpriteVisual()?;
            sprite.SetBrush(&self.compositor.CreateHostBackdropBrush()?)?;
            let clip = self.compositor.CreateRoundedRectangleGeometry()?;
            sprite.SetClip(&self.compositor.CreateGeometricClipWithGeometry(&clip)?)?;
            self.root.Children()?.InsertAtTop(&sprite)?;
            self.fragments.push((sprite, clip));
        }
        for (i, (sprite, clip)) in self.fragments.iter().enumerate() {
            if let Some(&(x, y, w, h, corner)) = shapes.get(i) {
                sprite.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
                sprite.SetSize(Vector2 { X: w, Y: h })?;
                clip.SetSize(Vector2 { X: w, Y: h })?;
                clip.SetCornerRadius(Vector2 { X: corner, Y: corner })?;
                sprite.SetIsVisible(true)?;
            } else {
                sprite.SetIsVisible(false)?;
            }
        }
        self.root.SetIsVisible(!shapes.is_empty())?;
        self.shown = shapes.to_vec();
        Ok(())
    }
}

impl Drop for Backdrop {
    fn drop(&mut self) {
        // Removing a failed/recreated backdrop must also remove its visuals from the shared live tree.
        if let Ok(children) = self.parent.Children() {
            let _ = children.Remove(&self.root);
        }
    }
}
