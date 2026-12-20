use super::*;
use mdshared_text::Bitmap;
use mdshared_ui::{gfx::Gfx, theme::LIGHT};

#[test]
fn extra_only_popup_does_not_claim_tab() {
    let mut a = address();
    a.bar.begin_edit_with("missing");
    a.receive(Request::Submit, Err(io::ErrorKind::NotFound.into()));
    render(&mut a);
    assert!(a.bar.is_completion_open());
    assert!(!a.owns_tab(false));
}

#[test]
fn cancelled_composition_cannot_claim_tab() {
    let mut a = address();
    a.bar.begin_edit_with("draft");
    render(&mut a);
    a.test_event(&host::Event::Preedit(mdshared_ui::textfield::Preedit::new(
        "ime".into(),
        None,
    )));
    assert!(a.owns_tab(false));
    assert!(!a.owns_tab(true));
    a.test_event(&host::Event::Focus(false));
    a.test_event(&host::Event::ImeDisabled);
    assert!(!a.owns_tab(false));
    a.bar.begin_edit_with("new");
    assert!(!a.owns_tab(false));
}

impl AddressBar {
    pub(crate) fn render_test(&mut self) {
        render(self);
    }
    pub(crate) fn test_event(&mut self, event: &host::Event) -> (bool, Option<Action>) {
        let (taken, _, action) =
            self.route(&mut Gfx::new(), 1., Mods::default(), event, Instant::now());
        (taken, action)
    }
    pub(crate) fn completion_test(&mut self) {
        self.bar.begin_edit_with(r"D:\Projects\md");
        suggestions(self);
        render(self);
    }
    pub(crate) fn draft_test(&self) -> &str {
        self.bar.text()
    }
    #[cfg(feature = "a11y")]
    pub(crate) fn test_chevron(&mut self) {
        let id = self.bar.pending_menu_request().unwrap();
        self.receive(
            Request::Menu(id),
            Ok(Reply::Children {
                folder: self.segment(1).unwrap(),
                names: vec!["child".into()],
            }),
        );
        render(self);
    }
    pub(crate) fn submit_for_test(&mut self, text: &str) -> Option<Action> {
        let mut gfx = Gfx::new();
        render(self);
        dispatch(
            self,
            &mut gfx,
            host_key(
                KeyName::Char('l'),
                Mods {
                    ctrl: true,
                    ..Default::default()
                },
            ),
        );
        dispatch(self, &mut gfx, host::Event::Text(text.into()));
        dispatch(self, &mut gfx, host_key(KeyName::Enter, Mods::default()))
    }
    pub(crate) fn edit_for_test(&mut self) {
        self.bar.begin_edit();
    }
}

fn address() -> AddressBar {
    let mut a = AddressBar::new(Skin::look_a(), NetServices::default());
    a.show(FolderPath::new(
        PathRoot::Drive('D'),
        vec!["Projects".into(), "mdfile".into()],
    ));
    a
}

fn host_key(name: KeyName, mods: Mods) -> host::Event {
    host::Event::Key(host::KeyPress {
        name: Some(name),
        mods,
        text: None,
        repeat: false,
    })
}

fn dispatch(a: &mut AddressBar, gfx: &mut Gfx, e: host::Event) -> Option<Action> {
    let (taken, _, action) = a.route(gfx, 1.0, Mods::default(), &e, Instant::now());
    assert!(taken);
    action
}

#[test]
fn review_side_buttons_can_leave_edit_but_keyboard_stays_in_field() {
    let mut a = address();
    let mut gfx = Gfx::new();
    render(&mut a);
    dispatch(&mut a, &mut gfx, host_key(KeyName::F(4), Mods::default()));
    render(&mut a);
    assert!(a.active());
    assert!(!a.permits_shortcut(&host_key(KeyName::Backspace, Mods::default())));
    for button in [host::Button::Back, host::Button::Forward] {
        let press = host::Event::Press {
            x: 640.,
            y: 130.,
            button,
            clicks: 1,
        };
        assert!(
            !a.route(&mut gfx, 1., Mods::default(), &press, Instant::now())
                .0
        );
        assert!(a.permits_shortcut(&press));
    }
    dispatch(
        &mut a,
        &mut gfx,
        host::Event::MenuKey {
            mods: Mods::default(),
            repeat: false,
        },
    );
    assert!(!a.permits_shortcut(&host::Event::Press {
        x: 640.,
        y: 130.,
        button: host::Button::Back,
        clicks: 1
    }));
    a.blur();
    assert!(!a.active());
}

#[test]
fn sidebar_focus_discards_composition_and_editor_draft() {
    let mut address = address();
    address.bar.begin_edit_with("draft");
    address
        .bar
        .preedit(mdshared_ui::textfield::Preedit::new("abc".into(), None));
    assert!(address.bar.field().preedit().is_some());
    address.blur();
    assert!(address.bar.field().preedit().is_none());
    assert!(!address.bar.is_editing() && address.bar.focused_item().is_none());
    assert_eq!(address.bar.text(), r"D:\Projects\mdfile");
}

#[test]
fn host_routes_reject_over_budget_before_changing_or_querying_the_draft() {
    use host::Event as E;
    let mut a = address();
    let mut gfx = Gfx::new();
    render(&mut a);
    dispatch(&mut a, &mut gfx, host_key(KeyName::F(4), Mods::default()));
    assert_eq!(a.bar.field().selected_text(), r"D:\Projects\mdfile");
    render(&mut a);
    let draft = "a".repeat(MAX_ADDRESS - 1);
    dispatch(&mut a, &mut gfx, E::Text(draft.clone()));
    assert_eq!(a.bar.text(), draft);
    let ctrl = Mods {
        ctrl: true,
        ..Default::default()
    };
    for event in [
        E::Text("é".into()),
        E::Preedit(mdshared_ui::textfield::Preedit::new("é".into(), None)),
        E::Key(host::KeyPress {
            name: Some(KeyName::Char('x')),
            mods: Mods::default(),
            text: Some("xx".into()),
            repeat: true,
        }),
        E::Key(host::KeyPress {
            name: None,
            mods: Mods::default(),
            text: Some("x".repeat(MAX_ADDRESS + 1)),
            repeat: false,
        }),
        host_key(KeyName::Char('v'), ctrl),
    ] {
        dispatch(&mut a, &mut gfx, event);
        assert_eq!(a.bar.text(), draft);
        assert!(a.bar.field().preedit().is_none());
        assert_eq!(a.bar.message().unwrap().0, "Address too long");
        assert!(a.debounce.is_none() && a.request.is_none());
    }
    // Check menu availability, without applying any system clipboard action.
    dispatch(
        &mut a,
        &mut gfx,
        E::MenuKey {
            mods: Mods::default(),
            repeat: false,
        },
    );
    let menu = a.bar.field_input().menu().unwrap().menu(0).unwrap();
    assert!(
        !menu
            .items
            .iter()
            .find(|r| r.id == ContextAction::Paste)
            .unwrap()
            .enabled
    );
    dispatch(&mut a, &mut gfx, host_key(KeyName::Escape, Mods::default()));
    dispatch(&mut a, &mut gfx, host_key(KeyName::Char('a'), ctrl));
    assert_eq!(insertion_room(&a.bar), MAX_ADDRESS);
    dispatch(&mut a, &mut gfx, E::Text("é".into()));
    assert_eq!(a.bar.text(), "é");
}

#[cfg(feature = "a11y")]
#[test]
fn host_accessible_replacement_checks_size_before_copy() {
    use mdshared_ui::a11y::{
        self,
        accesskit::{Action as A, ActionData, ActionRequest, TreeId},
    };
    let mut a = address();
    let mut gfx = Gfx::new();
    let alt = Mods {
        alt: true,
        ..Default::default()
    };
    dispatch(&mut a, &mut gfx, host_key(KeyName::Char('d'), alt));
    render(&mut a);
    let set = |s: String| {
        host::Event::Action(ActionRequest {
            target_tree: TreeId::ROOT,
            target_node: a11y::id("AddressField"),
            action: A::SetValue,
            data: Some(ActionData::Value(s.into())),
        })
    };
    dispatch(&mut a, &mut gfx, set("abc".into()));
    assert_eq!(a.bar.text(), "abc");
    dispatch(&mut a, &mut gfx, set("x".repeat(MAX_ADDRESS + 1)));
    assert_eq!(a.bar.text(), "abc");
    assert!(a.debounce.is_none());
}

#[test]
fn slow_probe_shows_progress_cancel_and_retry_without_a_network_call() {
    use mdfile_core::{
        listing::TIMEOUT_AFTER,
        net::{ServerKey, StartOpError},
    };
    let mut a = address();
    let mut gfx = Gfx::new();
    let now = Instant::now();
    let unc = r"\\nas\share\file.txt";
    let location = parse_address(unc, None, &env).unwrap();
    a.start(|| {});
    dispatch(
        &mut a,
        &mut gfx,
        host_key(
            KeyName::Char('l'),
            Mods {
                ctrl: true,
                ..Default::default()
            },
        ),
    );
    dispatch(&mut a, &mut gfx, host::Event::Text(unc.into()));
    a.cancel_work();
    // A held permit supplies deterministic time without touching a share.
    let (_, worker) = a
        .shell
        .prepare(
            &a.net,
            location.clone(),
            OpKind::Stat,
            Some(TIMEOUT_AFTER),
            now,
            None,
        )
        .unwrap();
    a.started(Request::Submit, now);
    assert_eq!(a.feedback_due(), Some(now + PROGRESS_LINE_AFTER));
    a.poll(now + PROGRESS_LINE_AFTER);
    assert!(matches!(a.pending, Some((_, LoadStage::ProgressLine))));
    assert_eq!(a.feedback_due(), Some(now + CONNECTING_AFTER));
    a.poll(now + CONNECTING_AFTER);
    assert!(a.bar.message().unwrap().0.starts_with("Connecting to"));
    assert_eq!(a.bar.extra_row().unwrap().label, "Cancel");
    dispatch(&mut a, &mut gfx, host_key(KeyName::Enter, Mods::default()));
    assert!(!worker.is_cancelled());
    render(&mut a);
    dispatch(&mut a, &mut gfx, host_key(KeyName::Down, Mods::default()));
    dispatch(&mut a, &mut gfx, host_key(KeyName::Enter, Mods::default()));
    assert!(worker.is_cancelled());
    assert!(!a.bar.is_editing());
    worker.finish(ShellReply::Submitted(Ok(None)));
    assert!(a.poll(now + TIMEOUT_AFTER).is_none());
    let server = ServerKey::unc("nas");
    a.net.reachability().record_timeout_server(&server, now);
    assert!(matches!(
        a.net.acquire(&location, OpKind::Stat, now),
        Err(StartOpError::Unreachable(_))
    ));
    a.bar.begin_edit_with(unc);
    dispatch(&mut a, &mut gfx, host_key(KeyName::Enter, Mods::default()));
    assert_eq!(a.bar.extra_row().unwrap().label, "Retry");
    render(&mut a);
    dispatch(&mut a, &mut gfx, host_key(KeyName::Down, Mods::default()));
    assert!(dispatch(&mut a, &mut gfx, host_key(KeyName::Enter, Mods::default())).is_none());
    assert_eq!(a.bar.text(), unc);
    assert_eq!(a.bar.extra_row().unwrap().label, "Retry");
    for err in [
        io::Error::from_raw_os_error(53),
        io::ErrorKind::TimedOut.into(),
        io::ErrorKind::PermissionDenied.into(),
    ] {
        a.receive(Request::Submit, Err(err));
        assert_eq!(a.bar.extra_row().unwrap().label, "Retry");
    }
    dispatch(&mut a, &mut gfx, host_key(KeyName::Escape, Mods::default()));
    assert!(!a.bar.is_editing());
}

#[test]
fn host_click_away_and_focus_loss_cancel_before_debounce() {
    let mut a = address();
    let mut gfx = Gfx::new();
    for away in [
        host::Event::Press {
            x: 900.0,
            y: 600.0,
            button: Button::Left,
            clicks: 1,
        },
        host::Event::Focus(false),
    ] {
        render(&mut a);
        let empty = a.layout.empty_rect();
        dispatch(
            &mut a,
            &mut gfx,
            host::Event::Press {
                x: empty.cx(),
                y: empty.cy(),
                button: Button::Left,
                clicks: 1,
            },
        );
        render(&mut a);
        dispatch(&mut a, &mut gfx, host::Event::Text("draft".into()));
        assert!(a.debounce.is_some());
        let (_, redraw, action) = a.route(&mut gfx, 1.0, Mods::default(), &away, Instant::now());
        assert!(redraw && action.is_none());
        assert!(!a.bar.is_editing() && a.debounce.is_none());
    }
}

fn render(a: &mut AddressBar) -> Bitmap {
    let mut image = Bitmap::new(1280, 800);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.0);
    let skin = Skin::look_a();
    let area = Rect::new(0.0, 0.0, 1280.0, 800.0);
    p.fill(area, LIGHT.page);
    p.fill(skin.bar_rect(area.w), LIGHT.bar);
    a.draw(&mut p, &LIGHT, skin, area, true);
    image
}

fn key(a: &mut AddressBar, k: KeyName) -> Option<Action> {
    let r = a.bar.key(&a.layout, &k, Mods::default(), None, false);
    a.handle(r, Instant::now())
}

fn suggestions(a: &mut AddressBar) {
    let id = a.bar.completion_request().unwrap();
    a.receive(
        Request::Complete(id),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: ["mdedit", "mdfile", "mdhub", "mdmail", "mdview"]
                .map(String::from)
                .to_vec(),
        }),
    );
}

#[test]
fn page_review_ambiguous_addresses_still_probe_and_select_files() {
    let root = crate::details::tests::Fixture::new("submit-ambiguous");
    std::fs::write(root.0.join("local.txt"), []).unwrap();
    let base = crate::navigation::start_folder(&root.0).unwrap();
    let mut a = address();
    a.show(base.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    a.start(move || tx.send(()).unwrap());
    assert!(a.submit_for_test("missing").is_none());
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(a.poll(Instant::now()).is_none());
    assert_eq!(a.bar.text(), "missing");
    assert!(a.bar.message().is_some());
    a.blur();
    assert!(a.submit_for_test("local.txt").is_none());
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let Some(Action::Navigate(dest)) = a.poll(Instant::now()) else {
        panic!("file selection")
    };
    assert_eq!(dest.folder, base);
    assert_eq!(dest.select.unwrap().name, "local.txt");
}

#[test]
fn page_review_unclassified_directory_submits_use_letter_permits() {
    let mut a = address();
    a.start(|| panic!("saturated probes should not start"));
    let location = parse_address(r"Z:\", None, &env).unwrap();
    let probes = a.net.address_probes();
    let held: Vec<_> = (0..a.net.config().max_ops_per_server)
        .map(|_| {
            probes
                .acquire(&location, OpKind::Stat, Instant::now())
                .unwrap()
        })
        .collect();
    for text in [r"Z:\", r"Z:\media\"] {
        assert!(a.submit_for_test(text).is_none());
        assert_eq!(a.bar.extra_row().unwrap().label, "Retry");
        assert!(a.lookup.deadline().is_none());
        a.blur();
    }
    drop(held);
    let drives = Arc::new(mdfile_core::net::MappedDriveTable::new());
    drives.set_mapped_unc('Z', "nas");
    let mut classified = AddressBar::new(Skin::look_a(), NetServices::with_classifier(drives));
    assert!(matches!(
        classified.submit_for_test(r"Z:\media\"),
        Some(Action::Navigate(_))
    ));
}

#[test]
fn debounce_to_worker_then_enter_and_cancel_before_delivery() {
    let mut a = address();
    let (tx, rx) = std::sync::mpsc::channel();
    a.start(move || {
        let _ = tx.send(());
    });
    let root = parse_address(env!("CARGO_MANIFEST_DIR"), None, &env).unwrap();
    a.show(root.as_folder().unwrap().clone());
    a.bar.begin_edit();
    let now = Instant::now();
    for draft in ["s", "sr"] {
        let r = a.bar.set_field_text(draft);
        a.handle(r, now);
        a.poll(now);
        assert!(a.lookup.deadline().is_none());
    }
    let due = a.debounce.unwrap();
    a.poll(due);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    a.poll(due);
    assert_eq!(a.bar.completions()[0].label, "src");
    render(&mut a);
    key(&mut a, KeyName::Down);
    let action = key(&mut a, KeyName::Enter);
    let action = if matches!(root.as_folder().unwrap().root(), PathRoot::Drive(_)) {
        assert!(action.is_none());
        assert!(a.lookup.deadline().is_some());
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        a.poll(Instant::now())
    } else {
        action
    };
    let Some(Action::Navigate(dest)) = action else {
        panic!()
    };
    assert!(a.lookup.deadline().is_none());
    assert_eq!(dest.folder, root.as_folder().unwrap().join_segment("src"));
    a.bar.set_field_text("Cargo.toml");
    key(&mut a, KeyName::Enter);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    key(&mut a, KeyName::Escape);
    assert!(a.poll(Instant::now()).is_none());
    assert_eq!(a.base(), &root);
}

#[test]
fn shell_suggestions_never_launch_a_virtual_folder() {
    let mut a = address();
    let (tx, rx) = std::sync::mpsc::channel();
    a.start(move || {
        let _ = tx.send(());
    });
    for (draft, count) in [("shell:do", 2), ("shell:control", 1)] {
        a.bar.begin_edit_with(draft);
        a.complete(Instant::now());
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(a.poll(Instant::now()).is_none());
        assert_eq!(a.bar.completions().len(), count);
    }
    assert_eq!(a.bar.completions()[0].detail, "opens in Explorer");
}

#[test]
fn review_tall_completion_card_keeps_field_secondary_click() {
    let mut a = address();
    a.bar.begin_edit();
    a.bar.set_field_text(r"D:\Projects\md");
    let id = a.bar.completion_request().unwrap();
    a.receive(
        Request::Complete(id),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: (0..12).map(|i| format!("md{i}")).collect(),
        }),
    );
    assert_eq!(a.bar.completions().len(), 12);
    let mut image = Bitmap::new(1280, 420);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut image, &mut gfx, 1.);
    a.draw(
        &mut p,
        &LIGHT,
        Skin::look_a(),
        Rect::new(0., 0., 1280., 420.),
        true,
    );
    let field = a.layout.field_rect();
    let card = a.completion_card.unwrap();
    dispatch(
        &mut a,
        &mut gfx,
        host::Event::Press {
            x: field.cx(),
            y: field.cy(),
            button: Button::Right,
            clicks: 1,
        },
    );
    assert!(a.bar.field_input().menu_open(), "{card:?} covers {field:?}");
    let top = field.bottom() + breadcrumb::MENU_GAP;
    assert_eq!(card.y, top.round());
    assert_eq!(card.h, 416. - top);
}

#[test]
fn painted_address_overlays_own_pointer_before_details() {
    let mut gfx = Gfx::new();
    for button in [Button::Right, Button::Left] {
        for region in 0..3 {
            let mut a = address();
            a.bar.begin_edit();
            a.bar.set_field_text(r"D:\Projects\md");
            if region == 0 {
                a.bar.set_error("Cannot find this folder");
            } else {
                suggestions(&mut a);
            }
            render(&mut a);
            let r = if region == 0 {
                a.layout.message_rect().unwrap()
            } else {
                a.completion_card.unwrap()
            };
            let x = r.cx();
            let y = if region == 2 { r.bottom() - 4. } else { r.cy() };
            dispatch(&mut a, &mut gfx, host::Event::PointerMove { x, y });
            dispatch(
                &mut a,
                &mut gfx,
                host::Event::Press {
                    x,
                    y,
                    button,
                    clicks: 1,
                },
            );
        }
    }
    let mut a = address();
    a.bar.begin_edit();
    render(&mut a);
    let event = host::Event::Press {
        x: 790.,
        y: 300.,
        button: Button::Left,
        clicks: 1,
    };
    assert!(
        !a.route(&mut gfx, 1., Mods::default(), &event, Instant::now())
            .0
    );
    assert!(!a.active());
}

#[test]
fn look_a_09_render_has_field_focus_and_five_drawn_rows() {
    let mut a = address();
    a.bar.begin_edit();
    a.bar.set_field_text(r"D:\Projects\md");
    suggestions(&mut a);
    render(&mut a);
    key(&mut a, KeyName::Down);
    key(&mut a, KeyName::Down);
    let bmp = render(&mut a);
    if std::env::var_os("MDFILE_ADDRESS_SPECIMEN").is_some() {
        bmp.write_png(std::path::Path::new("address-specimen.png"))
            .unwrap();
    }
    let rgb = |x: usize, y: usize| {
        let i = (1280 * y + x) * 4;
        [bmp.pixels[i + 2], bmp.pixels[i + 1], bmp.pixels[i]]
    };
    assert_eq!(rgb(164, 60), LIGHT.accent);
    assert_eq!(rgb(540, 60), LIGHT.field);
    assert_eq!(rgb(550, 60), LIGHT.bar);
    assert_eq!(rgb(350, 134), LIGHT.hover);
    for row in 0..5 {
        let y = 102 + row * 32;
        assert_eq!(rgb(188, y), Skin::look_a().folder_light);
    }
    assert!((260..276).any(|y| (180..530).any(|x| rgb(x, y) != LIGHT.popup)));
}

#[test]
fn select_all_down_tab_then_escape_and_click_away() {
    let mut a = address();
    render(&mut a);
    let r = a.layout.empty_rect();
    a.bar.press(&a.layout, r.cx(), r.cy());
    assert_eq!(a.bar.field().selected_text(), r"D:\Projects\mdfile");
    a.bar.set_field_text(r"D:\Projects\md");
    suggestions(&mut a);
    render(&mut a);
    key(&mut a, KeyName::Down);
    key(&mut a, KeyName::Down);
    key(&mut a, KeyName::Tab);
    assert_eq!(a.bar.text(), r"D:\Projects\mdfile\");
    assert!(a.debounce.is_some());
    key(&mut a, KeyName::Escape);
    assert!(a.debounce.is_none());
    assert!(!a.bar.is_editing());
    a.bar.begin_edit();
    a.bar.press(&a.layout, 50.0, 500.0);
    assert!(!a.bar.is_editing());
}

#[test]
fn repeated_query_rejects_stale_reply_and_missing_target_offers_explicit_search() {
    let mut a = address();
    a.bar.begin_edit_with("old");
    let old = a.bar.completion_request().unwrap();
    a.bar.set_field_text("new");
    a.bar.set_field_text("old");
    a.receive(
        Request::Complete(old),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: vec!["old".into()],
        }),
    );
    assert!(a.bar.completions().is_empty());
    a.receive(Request::Submit, Err(io::ErrorKind::NotFound.into()));
    assert_eq!(a.bar.text(), "old");
    assert_eq!(a.bar.message().unwrap().0, "No such folder");
    assert!(a.bar.extra_row().is_some());
    render(&mut a);
    key(&mut a, KeyName::Down);
    assert!(matches!(key(&mut a,KeyName::Enter),Some(Action::Search(s)) if s=="old"));
    a.search_unavailable();
    assert!(a.bar.is_editing());
    assert_eq!(a.bar.text(), "old");
    assert!(a.bar.extra_row().is_none());
}

#[test]
fn topology_rejects_late_z_file_completion_and_menu_replies() {
    let mut a = address();
    let now = Instant::now();
    let z = FolderPath::new(PathRoot::Drive('Z'), vec!["folder".into()]);
    a.show(FolderPath::new(PathRoot::Drive('C'), vec![]));
    a.bar.begin_edit_with(r"Z:\folder\file.txt");
    key(&mut a, KeyName::Enter);
    a.started(Request::Submit, now);
    a.drives_changed(|c| c == 'C');
    assert!(a.pending.is_some());
    a.drives_changed(|c| c == 'Z');
    assert!(
        a.finish_lookup(Ok(Reply::Navigate(Destination {
            folder: z.clone(),
            select: Some(mdfile_core::completion::FileTarget {
                name: "file.txt".into(),
                hidden: true
            })
        })))
        .is_none()
    );
    assert!(a.pending.is_none());
    a.bar.begin_edit_with(r"Z:\folder\f");
    a.complete(now);
    a.started(Request::Complete(a.bar.completion_request().unwrap()), now);
    a.drives_changed(|c| c == 'Z');
    let children = || {
        Ok(Reply::Children {
            folder: z.clone(),
            names: vec!["former".into()],
        })
    };
    a.finish_lookup(children());
    assert!(a.bar.completions().is_empty());
    a.blur();
    a.show(z.clone());
    render(&mut a);
    let r = a.layout.chevron_rect(1).unwrap();
    let response = a.bar.press(&a.layout, r.cx(), r.cy());
    a.handle(response, now);
    a.started(Request::Menu(a.bar.pending_menu_request().unwrap()), now);
    a.drives_changed(|c| c == 'Z');
    a.finish_lookup(children());
    assert!(!a.bar.is_popup_open());
}

#[test]
fn topology_retires_queued_file_success_even_before_its_wake() {
    let mut a = address();
    let (tx, rx) = std::sync::mpsc::channel();
    a.start(move || {
        let _ = tx.send(());
    });
    let root = parse_address(env!("CARGO_MANIFEST_DIR"), None, &env).unwrap();
    let PathRoot::Drive(letter) = root.as_folder().unwrap().root() else {
        return;
    };
    let path = root
        .as_folder()
        .unwrap()
        .join_segment("Cargo.toml")
        .edit_text();
    for replace in [false, true] {
        a.bar.begin_edit_with(&path);
        key(&mut a, KeyName::Enter);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        a.drives_changed(|c| (c == *letter) == replace);
        let action = a.poll(Instant::now());
        assert_eq!(
            matches!(
                action,
                Some(Action::Navigate(Destination {
                    select: Some(_),
                    ..
                }))
            ),
            !replace
        );
        a.blur();
    }
}

#[test]
fn topology_closes_delivered_menu_suggestions_and_retry() {
    let mut a = address();
    render(&mut a);
    let r = a.layout.chevron_rect(2).unwrap();
    let response = a.bar.press(&a.layout, r.cx(), r.cy());
    let Event::ChevronOpened(_, id) = response.clone().event().unwrap() else {
        panic!()
    };
    a.handle(response, Instant::now());
    a.receive(
        Request::Menu(id),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: vec!["old".into()],
        }),
    );
    a.drives_changed(|c| c == 'Z');
    assert!(a.bar.is_popup_open());
    a.drives_changed(|c| c == 'D');
    assert!(!a.bar.is_popup_open());
    a.bar.begin_edit_with(r"Z:\folder\f");
    a.complete(Instant::now());
    suggestions(&mut a);
    a.drives_changed(|c| c == 'D');
    assert!(!a.bar.completions().is_empty());
    a.drives_changed(|c| c == 'Z');
    assert!(a.bar.completions().is_empty());
    a.bar.begin_edit_with(r"Z:\folder\file.txt");
    key(&mut a, KeyName::Enter);
    a.fail(Request::Submit, "Retry");
    a.drives_changed(|c| c == 'Z');
    assert!(a.bar.extra_row().is_none());
    assert!(a.prompt.is_none());
}

#[test]
fn sibling_and_collapsed_segments_keep_absolute_depth() {
    let mut a = address();
    render(&mut a);
    let r = a.layout.chevron_rect(2).unwrap();
    let response = a.bar.press(&a.layout, r.cx(), r.cy());
    let Event::ChevronOpened(depth, id) = response.event().unwrap() else {
        panic!()
    };
    assert_eq!(depth, 2);
    a.receive(
        Request::Menu(id),
        Ok(Reply::Children {
            folder: a.segment(1).unwrap(),
            names: vec!["mdview".into()],
        }),
    );
    render(&mut a);
    key(&mut a, KeyName::Down);
    let Some(Action::Navigate(dest)) = key(&mut a, KeyName::Enter) else {
        panic!()
    };
    assert_eq!(dest.folder.to_path_string(), r"D:\Projects\mdview");
    a.show(FolderPath::new(
        PathRoot::Drive('D'),
        vec!["very long directory".into(); 10],
    ));
    render(&mut a);
    let first = a.layout.hidden_segments().start;
    let r = a.layout.overflow_rect().unwrap();
    a.bar.press(&a.layout, r.cx(), r.cy());
    render(&mut a);
    key(&mut a, KeyName::Down);
    let Some(Action::Navigate(dest)) = key(&mut a, KeyName::Enter) else {
        panic!()
    };
    assert_eq!(dest.folder.segments().len(), first);
}

#[test]
fn only_unambiguous_address_shortcuts_take_focus() {
    let mut m = Mods::default();
    assert!(shortcut(KeyName::F(4), m));
    m.alt = true;
    assert!(!shortcut(KeyName::F(4), m));
    assert!(shortcut(KeyName::Char('d'), m));
    m.ctrl = true;
    assert!(!shortcut(KeyName::Char('d'), m));
    m.alt = false;
    assert!(shortcut(KeyName::Char('l'), m));
}
