//! Exercise lost paints and abandoned work with a native message pump on our own
//! test window. No OLE drag, mouse input, keyboard input, or worker ticks are used.

#[cfg(windows)]
mod windows_test {
    use std::any::Any;
    use std::cell::{Cell, RefCell};
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::rc::Rc;
    use std::time::Duration;

    use mdshared_ui::gfx::{Painter, Rect};
    use mdshared_ui::host::{self, App, Config, Cx, Event, Presented};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::{ERROR_NOT_ENOUGH_QUOTA, HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        GetUpdateRect, RDW_NOINTERNALPAINT, RDW_VALIDATE, RedrawWindow, ValidateRect,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, KillTimer, MSG, PM_NOREMOVE, PM_REMOVE, PeekMessageW, PostMessageW,
        RegisterWindowMessageW, SetTimer, WM_APP, WM_PAINT,
    };
    use windows::core::{HRESULT, PCWSTR, w};

    const QUEUE_FILL: u32 = WM_APP + 39;

    thread_local! {
        static NATIVE_LOOP: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
        static NATIVE_PANIC: RefCell<Option<Box<dyn Any + Send>>> = RefCell::new(None);
    }

    enum Msg {
        Queue,
        WhileModal { expect_present: bool },
        Returned,
        Later,
        QueueDrop,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum InModal {
        QueuedDamage,
        NewDamage,
    }

    enum Stage {
        FirstPresent,
        Inside(InModal, u64),
        Modal,
        Recovery(u64),
        RequestLater,
        Later(u64),
        AwaitDrop,
        Dropped(u64),
    }

    struct Probe {
        stage: Stage,
        delivered: Rc<Cell<bool>>,
        inside_presented: Rc<Cell<Option<InModal>>>,
        passed: Rc<Cell<bool>>,
    }

    fn hwnd(cx: &Cx<'_, Msg>) -> HWND {
        let RawWindowHandle::Win32(window) = cx.window().window_handle().unwrap().as_raw() else {
            panic!("expected a Win32 window");
        };
        HWND(window.hwnd.get() as _)
    }

    fn registered(name: PCWSTR) -> u32 {
        // SAFETY: callers pass static NUL-terminated Win32 message names.
        let id = unsafe { RegisterWindowMessageW(name) };
        assert_ne!(id, 0);
        id
    }

    fn dispatch_one(hwnd: Option<HWND>, id: u32) -> bool {
        // SAFETY: pump only the requested message on this test's UI thread.
        unsafe {
            let mut msg = MSG::default();
            if !PeekMessageW(&mut msg, hwnd, id, id, PM_REMOVE).as_bool() {
                return false;
            }
            DispatchMessageW(&msg);
            true
        }
    }

    fn until_delivered(delivered: &Cell<bool>) {
        let wake = registered(w!("Winit::WakeupMsg"));
        while !delivered.get() {
            assert!(
                dispatch_one(None, wake),
                "a Proxy message was not delivered"
            );
        }
    }

    fn remove_pending_paint(hwnd: HWND) {
        // SAFETY: hwnd is our test window, which remains live throughout the native loops.
        unsafe {
            let mut msg = MSG::default();
            assert!(
                PeekMessageW(&mut msg, Some(hwnd), WM_PAINT, WM_PAINT, PM_NOREMOVE).as_bool(),
                "the host did not schedule a paint to remove"
            );
            assert!(
                RedrawWindow(Some(hwnd), None, None, RDW_NOINTERNALPAINT | RDW_VALIDATE).as_bool()
            );
            assert!(
                !PeekMessageW(&mut msg, Some(hwnd), WM_PAINT, WM_PAINT, PM_NOREMOVE).as_bool(),
                "the paint was not removed"
            );
        }
    }

    fn native_loop(f: impl FnOnce() + 'static) {
        assert!(
            NATIVE_LOOP
                .with(|slot| slot.replace(Some(Box::new(f))))
                .is_none()
        );
        // SAFETY: the timer uses this thread's queue and has a callback with the Win32 ABI.
        assert_ne!(unsafe { SetTimer(None, 0, 1, Some(native_timer)) }, 0);
    }

    unsafe extern "system" fn native_timer(_: HWND, _: u32, timer: usize, _: u32) {
        let result = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: this callback received the identifier from the thread timer above.
            unsafe { KillTimer(None, timer) }.unwrap();
            NATIVE_LOOP
                .with(|slot| slot.take())
                .expect("native loop scheduled")();
        }));
        if let Err(payload) = result {
            NATIVE_PANIC.with(|slot| slot.replace(Some(payload)));
        }
    }

    fn fill_own_queue(hwnd: HWND) {
        for _ in 0..65_536 {
            // SAFETY: post only a private, pointer-free message to our test window.
            if let Err(error) =
                unsafe { PostMessageW(Some(hwnd), QUEUE_FILL, WPARAM(0), LPARAM(0)) }
            {
                assert_eq!(error.code(), HRESULT::from_win32(ERROR_NOT_ENOUGH_QUOTA.0));
                return;
            }
        }
        panic!("test thread message queue did not hit its quota");
    }

    fn drain_own_queue(hwnd: HWND) {
        let mut msg = MSG::default();
        // SAFETY: remove only the private filler messages posted to our test window.
        while unsafe { PeekMessageW(&mut msg, Some(hwnd), QUEUE_FILL, QUEUE_FILL, PM_REMOVE) }
            .as_bool()
        {}
    }

    impl App for Probe {
        type Message = Msg;

        fn start(&mut self, cx: &mut Cx<'_, Msg>) {
            cx.timer_at("timeout", cx.now() + Duration::from_secs(4));
        }

        fn event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
            if matches!(event, Event::ModalDropped) {
                assert!(matches!(self.stage, Stage::AwaitDrop));
                self.stage = Stage::Dropped(cx.next_frame());
                // The abandoned work must redraw without new app damage.
            }
        }

        fn message(&mut self, cx: &mut Cx<'_, Msg>, msg: Msg) {
            match msg {
                Msg::Queue => {
                    self.stage = Stage::Inside(InModal::QueuedDamage, cx.next_frame());
                    let hwnd = hwnd(cx);
                    let proxy = cx.proxy();
                    let delivered = self.delivered.clone();
                    let inside_presented = self.inside_presented.clone();
                    assert!(cx.run_modal(move || {
                        // Only host messages are pumped until the first paint is due.
                        let wake = registered(w!("Winit::WakeupMsg"));
                        while dispatch_one(None, wake) {}
                        assert!(
                            dispatch_one(Some(hwnd), WM_PAINT),
                            "queued damage did not get a paint at modal start"
                        );
                        assert!(inside_presented.get() == Some(InModal::QueuedDamage));

                        for expect_present in [false, true, false] {
                            delivered.set(false);
                            assert!(proxy.send(Msg::WhileModal { expect_present }));
                            until_delivered(&delivered);
                            if expect_present {
                                assert!(
                                    dispatch_one(Some(hwnd), WM_PAINT),
                                    "new damage did not revive a lost paint inside the modal loop"
                                );
                                assert!(inside_presented.get() == Some(InModal::NewDamage));
                            } else {
                                remove_pending_paint(hwnd);
                            }
                        }
                        Msg::Returned
                    }));
                    cx.request_redraw_all();
                }
                Msg::WhileModal { expect_present } => {
                    if expect_present {
                        self.stage = Stage::Inside(InModal::NewDamage, cx.next_frame());
                    }
                    cx.request_redraw_all();
                }
                Msg::Returned => {
                    self.stage = Stage::Recovery(cx.next_frame());
                    // ModalEnded supplies the repaint. An idle app adds no damage.
                }
                Msg::Later => {
                    // SAFETY: clear any unrelated system damage from our own window
                    // before measuring the update region of the next ordinary redraw.
                    assert!(unsafe { ValidateRect(Some(hwnd(cx)), None) }.as_bool());
                    self.stage = Stage::Later(cx.next_frame());
                    cx.request_redraw_all();
                }
                Msg::QueueDrop => {
                    self.stage = Stage::AwaitDrop;
                    let hwnd = hwnd(cx);
                    assert!(cx.run_modal(|| panic!("abandoned work ran")));
                    assert!(dispatch_one(
                        Some(hwnd),
                        registered(w!("mdshared.host.run_modal"))
                    ));
                    // The subclass deferred the message because this app callback is busy.
                    // A full queue makes its real PostMessageW repost fail on return.
                    fill_own_queue(hwnd);
                    cx.request_redraw_all();
                }
            }
            self.delivered.set(true);
        }

        fn presented(&mut self, cx: &mut Cx<'_, Msg>, report: &Presented) {
            if !report.ok || !report.on_screen || report.repeat {
                return;
            }
            match self.stage {
                Stage::FirstPresent => {
                    self.stage = Stage::Modal;
                    let hwnd = hwnd(cx);
                    let proxy = cx.proxy();
                    let delivered = self.delivered.clone();
                    native_loop(move || {
                        delivered.set(false);
                        assert!(proxy.send(Msg::Queue));
                        until_delivered(&delivered);
                        remove_pending_paint(hwnd);

                        assert!(dispatch_one(
                            Some(hwnd),
                            registered(w!("mdshared.host.run_modal"))
                        ));
                        delivered.set(false);
                        until_delivered(&delivered);
                        // A surrounding native loop can lose the ModalEnded paint too.
                        remove_pending_paint(hwnd);
                    });
                }
                Stage::Inside(kind, frame) if report.frame >= frame => {
                    self.stage = Stage::Modal;
                    self.inside_presented.set(Some(kind));
                }
                Stage::Recovery(frame) if report.frame >= frame => {
                    self.stage = Stage::RequestLater;
                    assert!(cx.proxy().send(Msg::Later));
                }
                Stage::Later(frame) if report.frame >= frame => {
                    // SAFETY: Winit validates our live test window after this callback.
                    assert!(
                        !unsafe { GetUpdateRect(hwnd(cx), None, false) }.as_bool(),
                        "ordinary redraw invalidated the native client area"
                    );
                    self.stage = Stage::AwaitDrop;
                    let hwnd = hwnd(cx);
                    let proxy = cx.proxy();
                    let delivered = self.delivered.clone();
                    native_loop(move || {
                        delivered.set(false);
                        assert!(proxy.send(Msg::QueueDrop));
                        until_delivered(&delivered);
                        drain_own_queue(hwnd);
                        remove_pending_paint(hwnd);
                    });
                }
                Stage::Dropped(frame) if report.frame >= frame => {
                    self.passed.set(true);
                    cx.exit();
                }
                _ => {}
            }
        }

        fn timer_fired(&mut self, cx: &mut Cx<'_, Msg>, _name: &str) {
            cx.exit();
        }

        fn draw(&mut self, _cx: &mut Cx<'_, Msg>, _p: &mut Painter, _damage: Rect) {}
    }

    pub fn run() {
        let passed = Rc::new(Cell::new(false));
        host::run(
            Config::new("S3 modal redraw test")
                .background(true)
                .os_drag_and_drop(false),
            Probe {
                stage: Stage::FirstPresent,
                delivered: Rc::new(Cell::new(false)),
                inside_presented: Rc::new(Cell::new(None)),
                passed: passed.clone(),
            },
        )
        .unwrap();
        if let Some(payload) = NATIVE_PANIC.with(|slot| slot.take()) {
            resume_unwind(payload);
        }
        assert!(
            passed.get(),
            "no fresh frame after modal exit, a later redraw, or a failed deferred repost"
        );
        eprintln!(
            "modal-redraw verified queued, in-modal, exit, ordinary, and dropped-work paints"
        );
    }
}

fn main() {
    #[cfg(windows)]
    windows_test::run();
}
