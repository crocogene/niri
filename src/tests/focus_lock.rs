use smithay::backend::input::{InputEvent, InputTime, KeyState};
use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_toplevel;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::KeyboardInteractivity;
use smithay::utils::{Point, SERIAL_COUNTER};
use wayland_client::protocol::wl_pointer;
use wayland_client::protocol::wl_surface::WlSurface;

use niri_config::{Action, MruFilter, MruScope, WorkspaceReference};

use super::Fixture;
use crate::protocols::foreign_toplevel::ForeignToplevelHandler;
use crate::tests::client::{ClientId, LayerConfigureProps};
use crate::tests::test_input_backend::{TestInputBackend, TestKeyboardKeyEvent};

/// Creates and maps a window for the client, returning its surface.
///
/// The window commits the size that niri proposed for it, so that its input region covers the
/// whole tile (needed for hit-testing clicks).
/// Creates and maps a window for the client, returning its surface.
///
/// If niri sends a new configure after the map, the window commits the configured size, so that
/// its input region covers the whole tile (needed for hit-testing clicks). A window mapped
/// without activation (in particular, while the focus lock is engaged) gets no new configure: its
/// initial configure already carries the size.
fn map_window(f: &mut Fixture, id: ClientId) -> WlSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);

    let window = f.client(id).window(&surface);
    let initial_serial = window.configures_received.last().unwrap().0;
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let window = f.client(id).window(&surface);
    let (serial, size) = {
        let last = window.configures_received.last().unwrap();
        (last.0, last.1.size)
    };
    if serial != initial_serial {
        window.set_size(size.0 as u16, size.1 as u16);
        window.ack_last_and_commit();
        f.double_roundtrip(id);
    }

    surface
}

/// The surface that currently has keyboard focus in the client, if any.
fn keyboard_focus_surface(f: &mut Fixture, id: ClientId) -> Option<WlSurface> {
    let client = f.client(id);
    client
        .state
        .seats
        .values()
        .find_map(|seat| seat.keyboard.as_ref().and_then(|k| k.surface.clone()))
}

fn do_action(f: &mut Fixture, action: Action) {
    f.niri_state().do_action(action, false, InputTime::now());
}

fn lock(f: &mut Fixture) {
    do_action(f, Action::LockFocusLock);
    assert!(f.niri().layout.is_focus_locked());
}

fn unlock(f: &mut Fixture) {
    do_action(f, Action::UnlockFocusLock);
    assert!(!f.niri().layout.is_focus_locked());
}

/// Window counts per workspace, in order.
fn window_counts(f: &mut Fixture) -> Vec<usize> {
    f.niri()
        .layout
        .workspaces()
        .map(|(_, _, ws)| ws.windows().count())
        .collect()
}

/// Whether any of the window's recent configures carries the given xdg state.
fn has_state(
    f: &mut Fixture,
    id: ClientId,
    surface: &WlSurface,
    state: xdg_toplevel::State,
) -> bool {
    f.client(id)
        .window(surface)
        .configures_received
        .iter()
        .any(|(_, c)| c.states.contains(&state))
}

/// Whether any of the window's recent configures carries the given size.
fn has_size(f: &mut Fixture, id: ClientId, surface: &WlSurface, size: (i32, i32)) -> bool {
    f.client(id)
        .window(surface)
        .configures_received
        .iter()
        .any(|(_, c)| c.size == size)
}

/// Focuses the first (leftmost) window of the two-window tests.
///
/// Mapping the second window takes the focus, so re-focus the first one.
fn focus_first_window(f: &mut Fixture, id1: ClientId, s1: &WlSurface) {
    do_action(f, Action::FocusColumnLeft);
    f.double_roundtrip(id1);
    assert_eq!(keyboard_focus_surface(f, id1), Some(s1.to_owned()));
}

/// Sends a key press or release through the real input path.
fn send_key(f: &mut Fixture, key: &str, down: bool) {
    let state = f.niri_state();

    let keyboard = state.niri.seat.get_keyboard().unwrap();
    let code = keyboard.with_xkb_state(state, |xkb| {
        let xkb = xkb.xkb().lock().unwrap();
        let keymap = unsafe { xkb.keymap() };
        keymap.key_by_name(key).expect("unknown key")
    });

    let key_state = if down {
        KeyState::Pressed
    } else {
        KeyState::Released
    };

    state.process_input_event(InputEvent::<TestInputBackend>::Keyboard {
        event: TestKeyboardKeyEvent {
            time: InputTime::from_micros(0),
            code,
            state: key_state,
            count: 1, // niri doesn't use this
        },
    });
}

/// Maps an overlay layer surface with the given keyboard interactivity, returning its surface.
fn map_overlay_layer(
    f: &mut Fixture,
    id: ClientId,
    kb_interactivity: KeyboardInteractivity,
) -> WlSurface {
    let layer = f.client(id).create_layer(None, Layer::Overlay, "");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((100, 100)),
        kb_interactivity: Some(kb_interactivity),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);

    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(100, 100);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);

    surface
}

/// Creates, grabs and maps a popup parented to `parent_surface`, returning its surface.
///
/// The grab must precede the mapping commit, or the server posts `xdg_popup::Error::InvalidGrab`
/// (Smithay processes the grab on the initial commit, so the grab request must be queued before
/// it).
fn create_grabbed_popup(f: &mut Fixture, id: ClientId, parent_surface: &WlSurface) -> WlSurface {
    let popup = f.client(id).create_popup(parent_surface);
    popup.grab(1);
    popup.commit();
    let popup_surface = popup.surface.clone();
    f.roundtrip(id);

    let popup = f.client(id).popup(&popup_surface);
    popup.attach_new_buffer();
    popup.ack_last_and_commit();
    f.double_roundtrip(id);

    popup_surface
}

#[test]
fn locked_window_maps_new_windows_unfocused() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));

    lock(&mut f);

    // A new client maps unfocused.
    let id2 = f.add_client();
    let s2 = map_window(&mut f, id2);

    assert_eq!(keyboard_focus_surface(&mut f, id2), None);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1));
    assert!(!has_state(&mut f, id2, &s2, xdg_toplevel::State::Activated));

    unlock(&mut f);

    // New windows map focused again.
    let id3 = f.add_client();
    let s3 = map_window(&mut f, id3);
    assert_eq!(keyboard_focus_surface(&mut f, id3), Some(s3));
}

#[test]
fn focus_actions_are_blocked() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    let id2 = f.add_client();
    let _s2 = map_window(&mut f, id2);

    focus_first_window(&mut f, id1, &s1);

    lock(&mut f);

    // IPC focus-window on the other window.
    let focus_id = f.niri().layout.focus().unwrap().id().get();
    let other_id = f
        .niri()
        .layout
        .windows()
        .map(|(_, win)| win.id().get())
        .find(|id| *id != focus_id)
        .unwrap();

    do_action(&mut f, Action::FocusWindow(other_id));
    do_action(&mut f, Action::FocusColumnRight);
    do_action(&mut f, Action::FocusWorkspaceDown);
    do_action(&mut f, Action::FocusWorkspace(WorkspaceReference::Index(2)));
    do_action(&mut f, Action::FocusMonitorRight);
    do_action(&mut f, Action::FocusWindowPrevious(MruScope::All, MruFilter::All));
    do_action(&mut f, Action::SwitchFocusBetweenFloatingAndTiling);

    // The focus didn't move.
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1));
    assert_eq!(keyboard_focus_surface(&mut f, id2), None);
}

#[test]
fn close_window_blocked_for_focused() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    let id2 = f.add_client();
    let s2 = map_window(&mut f, id2);

    focus_first_window(&mut f, id1, &s1);

    lock(&mut f);

    let focus_id = f.niri().layout.focus().unwrap().id().get();
    let other_id = f
        .niri()
        .layout
        .windows()
        .map(|(_, win)| win.id().get())
        .find(|id| *id != focus_id)
        .unwrap();

    // `close-window` is blocked.
    do_action(&mut f, Action::CloseWindow);
    f.double_roundtrip(id1);
    assert!(!f.client(id1).window(&s1).close_requested);

    // `close-window-by-id` on the focused window is blocked.
    do_action(&mut f, Action::CloseWindowById(focus_id));
    f.double_roundtrip(id1);
    assert!(!f.client(id1).window(&s1).close_requested);

    // The foreign toplevel close on the focused window is blocked.
    {
        let state = f.niri_state();
        let surface = state.niri.layout.focus().unwrap().toplevel().wl_surface().clone();
        ForeignToplevelHandler::close(state, surface);
    }
    f.double_roundtrip(id1);
    assert!(!f.client(id1).window(&s1).close_requested);

    // `close-window-by-id` on another window works.
    do_action(&mut f, Action::CloseWindowById(other_id));
    f.double_roundtrip(id2);
    assert!(f.client(id2).window(&s2).close_requested);
    assert!(!f.client(id1).window(&s1).close_requested);
    assert!(f.niri().layout.is_focus_locked());

    unlock(&mut f);

    // After unlocking, the focused window can be closed.
    do_action(&mut f, Action::CloseWindow);
    f.double_roundtrip(id1);
    assert!(f.client(id1).window(&s1).close_requested);
}

#[test]
fn move_focused_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    let id2 = f.add_client();
    let _s2 = map_window(&mut f, id2);

    // Both windows are on the first workspace (plus the always-present trailing empty one).
    assert_eq!(window_counts(&mut f), vec![2, 0]);

    focus_first_window(&mut f, id1, &s1);

    lock(&mut f);

    // Moving the focused window away with focus=false is blocked: the focus would drop onto a
    // different window.
    do_action(&mut f, Action::MoveColumnToWorkspaceDown(false));
    f.double_roundtrip(id1);
    assert_eq!(window_counts(&mut f), vec![2, 0]);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id2), None);

    // Moving with focus=true is allowed: the focus follows the moved window.
    do_action(&mut f, Action::MoveColumnToWorkspaceDown(true));
    f.double_roundtrip(id1);
    f.double_roundtrip(id2);
    assert_eq!(window_counts(&mut f), vec![1, 1, 0]);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id2), None);

    // Complete the workspace switch animation so that workspaces can be cleaned up during the
    // next move.
    f.niri_complete_animations();

    // Moving another window away by id with focus=false works and doesn't move the focus.
    let focus_id = f.niri().layout.focus().unwrap().id().get();
    let other_id = f
        .niri()
        .layout
        .windows()
        .map(|(_, win)| win.id().get())
        .find(|id| *id != focus_id)
        .unwrap();
    do_action(
        &mut f,
        Action::MoveWindowToWorkspaceById {
            window_id: other_id,
            reference: WorkspaceReference::Index(2),
            focus: false,
        },
    );
    f.double_roundtrip(id1);
    f.double_roundtrip(id2);
    // The now-empty source workspace is cleaned up.
    assert_eq!(window_counts(&mut f), vec![2, 0]);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id2), None);
}

#[test]
fn resize_and_maximize_still_work() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);

    lock(&mut f);

    do_action(
        &mut f,
        Action::SetWindowWidth(niri_ipc::SizeChange::SetFixed(500)),
    );
    f.double_roundtrip(id1);
    assert!(has_size(&mut f, id1, &s1, (500, 1048)));
    assert!(has_state(&mut f, id1, &s1, xdg_toplevel::State::Activated));

    // Commit the size so that the next size-only configure isn't throttled.
    {
        let window = f.client(id1).window(&s1);
        window.ack_last_and_commit();
    }
    f.roundtrip(id1);

    do_action(
        &mut f,
        Action::SetWindowHeight(niri_ipc::SizeChange::SetFixed(400)),
    );
    f.double_roundtrip(id1);
    assert!(has_size(&mut f, id1, &s1, (500, 400)));

    {
        let window = f.client(id1).window(&s1);
        window.ack_last_and_commit();
    }
    f.roundtrip(id1);

    do_action(&mut f, Action::MaximizeWindowToEdges);
    f.double_roundtrip(id1);
    assert!(has_state(&mut f, id1, &s1, xdg_toplevel::State::Maximized));
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
}

/// Moves the pointer to the given position and clicks the left button.
///
/// The pointer is positioned through the compositor: the virtual pointer motion requests are not
/// reliably delivered without a bound output. The click itself goes through the real input path.
fn move_pointer_and_click(f: &mut Fixture, id: ClientId, target: (f64, f64)) {
    f.niri_state().move_cursor(Point::from(target));

    let pointer = f.client(id).state.virtual_pointer();
    pointer.button(0, 0x110, wl_pointer::ButtonState::Pressed);
    pointer.frame();
    pointer.button(0, 0x110, wl_pointer::ButtonState::Released);
    pointer.frame();
}

#[test]
fn pointer_click_does_not_move_focus() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    let id2 = f.add_client();
    let s2 = map_window(&mut f, id2);

    focus_first_window(&mut f, id1, &s1);

    lock(&mut f);

    // Click the second window.
    move_pointer_and_click(&mut f, id1, (1400., 500.));
    f.double_roundtrip(id1);
    f.double_roundtrip(id2);

    // The focus is unchanged.
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id2), None);
    assert!(f.niri().layout.is_focus_locked());

    unlock(&mut f);

    // After unlocking, clicking moves the focus.
    move_pointer_and_click(&mut f, id1, (1400., 500.));
    f.double_roundtrip(id1);
    f.double_roundtrip(id2);

    assert_eq!(keyboard_focus_surface(&mut f, id2), Some(s2.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id1), None);
}

#[test]
fn locked_window_destroyed_disengages_lock() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    let id2 = f.add_client();
    let s2 = map_window(&mut f, id2);

    focus_first_window(&mut f, id1, &s1);

    lock(&mut f);

    // The locked client destroys its window: unmap through a null buffer commit.
    {
        let window = f.client(id1).window(&s1);
        window.attach_null();
        window.commit();
    }
    f.double_roundtrip(id1);
    f.double_roundtrip(id2);

    // The lock disengaged and the focus moved naturally to the next window.
    assert!(!f.niri().layout.is_focus_locked());
    assert_eq!(keyboard_focus_surface(&mut f, id2), Some(s2.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id1), None);
}

#[test]
fn unlock_restores_normal_behavior() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    let id2 = f.add_client();
    let s2 = map_window(&mut f, id2);

    focus_first_window(&mut f, id1, &s1);

    lock(&mut f);

    // While locked, toggling the lock reports the right state and focus actions don't work.
    do_action(&mut f, Action::ToggleFocusLock);
    assert!(!f.niri().layout.is_focus_locked());
    do_action(&mut f, Action::ToggleFocusLock);
    assert!(f.niri().layout.is_focus_locked());

    unlock(&mut f);

    // Normal behavior is restored.
    do_action(&mut f, Action::FocusColumnRight);
    f.double_roundtrip(id1);
    f.double_roundtrip(id2);
    assert_eq!(keyboard_focus_surface(&mut f, id2), Some(s2.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id1), None);

    // A new window maps focused.
    let id3 = f.add_client();
    let _s3 = map_window(&mut f, id3);
    assert_ne!(keyboard_focus_surface(&mut f, id3), None);
}

#[test]
fn toggle_focus_lock_with_no_windows() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    // Locking with nothing focused works.
    lock(&mut f);

    // With nothing focused at lock time, the first window takes the focus: there is nothing to
    // protect.
    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert!(f.niri().layout.is_focus_locked());

    // A further window still maps unfocused.
    let id2 = f.add_client();
    let s2 = map_window(&mut f, id2);
    assert_eq!(keyboard_focus_surface(&mut f, id2), None);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert!(!has_state(&mut f, id2, &s2, xdg_toplevel::State::Activated));

    // Destroying the window keeps the lock on: there was no locked window to track.
    {
        let window = f.client(id1).window(&s1);
        window.attach_null();
        window.commit();
    }
    f.double_roundtrip(id1);
    f.double_roundtrip(id2);
    assert!(f.niri().layout.is_focus_locked());

    // The focus moved naturally to the remaining window.
    assert_eq!(keyboard_focus_surface(&mut f, id2), Some(s2.clone()));
    assert_eq!(keyboard_focus_surface(&mut f, id1), None);
}

#[test]
fn popup_grab_on_layer_surface_cannot_steal_keyboard() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);

    lock(&mut f);

    // Map an on-demand overlay layer surface: the "tray".
    let layer_surface = map_overlay_layer(&mut f, id1, KeyboardInteractivity::OnDemand);

    // Create and grab the popup: the "tray context menu". The popup must be grabbed before the
    // mapping commit (see create_grabbed_popup).
    let popup_surface = create_grabbed_popup(&mut f, id1, &layer_surface);

    // The locked window keeps the keyboard; the popup got no keyboard events.
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert_eq!(f.client(id1).state.format_recent_keyboard_events(&popup_surface), "");

    // A key press goes to the locked window, not the popup.
    send_key(&mut f, "LatQ", true);
    send_key(&mut f, "LatQ", false);
    f.roundtrip(id1);
    assert!(f.client(id1).state.format_recent_keyboard_events(&s1).contains("key pressed"));
    assert_eq!(f.client(id1).state.format_recent_keyboard_events(&popup_surface), "");

    // Destroy the popup and the layer surface (not null commits: a grab ends on resource
    // destruction only). The locked window still has the keyboard.
    f.client(id1).popup(&popup_surface).destroy();
    f.client(id1).layer(&layer_surface).destroy();
    f.double_roundtrip(id1);

    send_key(&mut f, "LatQ", true);
    send_key(&mut f, "LatQ", false);
    f.roundtrip(id1);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert!(f.client(id1).state.format_recent_keyboard_events(&s1).contains("key pressed"));
    assert_eq!(f.client(id1).state.format_recent_keyboard_events(&popup_surface), "");

    unlock(&mut f);

    // The keyboard stays on the window after unlocking.
    send_key(&mut f, "LatQ", true);
    send_key(&mut f, "LatQ", false);
    f.roundtrip(id1);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
    assert!(f.client(id1).state.format_recent_keyboard_events(&s1).contains("key pressed"));
}

#[test]
fn popup_grab_of_locked_window_keeps_keyboard() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);

    lock(&mut f);

    // A popup parented to the locked window itself (e.g. the app's own menu) still gets the
    // keyboard grab: its root matches the pinned focus, so there is no desync to prevent.
    let popup_surface = create_grabbed_popup(&mut f, id1, &s1);

    // The popup only takes keyboard focus on the first key press (the grab doesn't move the
    // focus on its own).
    send_key(&mut f, "LatQ", true);
    send_key(&mut f, "LatQ", false);
    f.double_roundtrip(id1);

    let events = f.client(id1).state.format_recent_keyboard_events(&popup_surface);
    assert!(events.contains("enter"));
    assert!(events.contains("key pressed"));

    // The locked window's keyboard state is untouched otherwise.
    assert!(f.niri().layout.is_focus_locked());
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(popup_surface));
}

#[test]
fn popup_grab_without_focus_lock_unaffected() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let _s1 = map_window(&mut f, id1);

    // Without the focus lock, the layer gets on-demand keyboard focus on map.
    let layer_surface = map_overlay_layer(&mut f, id1, KeyboardInteractivity::OnDemand);
    let events = f.client(id1).state.format_recent_keyboard_events(&layer_surface);
    assert!(events.contains("enter"));

    let popup_surface = create_grabbed_popup(&mut f, id1, &layer_surface);

    // The popup takes keyboard focus on the first key press.
    send_key(&mut f, "LatQ", true);
    send_key(&mut f, "LatQ", false);
    f.double_roundtrip(id1);

    let events = f.client(id1).state.format_recent_keyboard_events(&popup_surface);
    assert!(events.contains("enter"));
    assert!(events.contains("key pressed"));
}

#[test]
fn layer_on_demand_focus_not_granted_while_locked() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);

    lock(&mut f);

    // Mapping an on-demand layer surface while locked doesn't grant it on-demand focus (it would
    // be granted without the fix).
    let _layer_surface = map_overlay_layer(&mut f, id1, KeyboardInteractivity::OnDemand);
    f.roundtrip(id1);
    assert!(f.niri().layer_shell_on_demand_focus.is_none());

    // After unlocking, stale on-demand focus state can't resurrect: the keyboard stays on the
    // locked window instead of moving to the layer surface.
    unlock(&mut f);
    f.roundtrip(id1);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
}

#[test]
fn update_keyboard_focus_repairs_desynced_seat_focus() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);

    lock(&mut f);

    // A None-interactivity layer surface: it can never legitimately take keyboard focus, so the
    // assertions below would be wrong by construction with an interactive layer surface.
    let _layer_surface = map_overlay_layer(&mut f, id1, KeyboardInteractivity::None);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));

    // Manually desync the seat focus from niri's (pinned) cached focus. The seat focus lives on
    // the server-side surface handle, which is a distinct type from the test client's. No
    // roundtrip here: a roundtrip runs refresh(), which would repair the desync through the
    // very code under test.
    let server_surface = f
        .niri()
        .mapped_layer_surfaces
        .keys()
        .next()
        .unwrap()
        .wl_surface()
        .clone();
    {
        let state = f.niri_state();
        let keyboard = state.niri.seat.get_keyboard().unwrap();
        keyboard.set_focus(state, Some(server_surface.clone()), SERIAL_COUNTER.next_serial());
        assert_eq!(keyboard.current_focus(), Some(server_surface));
    }

    // update_keyboard_focus() repairs the seat focus back to the locked window.
    f.niri_state().update_keyboard_focus();
    f.roundtrip(id1);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));

    // Calling it again must not re-detect a desync: the repaired state is stable, there is no
    // repair loop.
    f.niri_state().update_keyboard_focus();
    f.roundtrip(id1);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));

    unlock(&mut f);
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));
}

/// After the popup is destroyed, the keyboard must not be left on the popup surface (a live,
/// role-less surface whose xdg_popup/xdg_surface are gone), and the next key must not be
/// delivered to the popup root (the layer surface).
#[test]
fn popup_close_restores_keyboard_to_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));

    let id1 = f.add_client();
    let s1 = map_window(&mut f, id1);

    // A layer surface that can take popup grabs but never got on-demand focus: map with
    // interactivity None, then switch to OnDemand (the switch isn't a map, so no on-demand focus
    // is granted, while popups still get keyboard grabs).
    let layer_surface = {
        let layer = f.client(id1).create_layer(None, Layer::Overlay, "");
        let surface = layer.surface.clone();
        layer.set_configure_props(LayerConfigureProps {
            size: Some((100, 100)),
            kb_interactivity: Some(KeyboardInteractivity::None),
            ..Default::default()
        });
        layer.commit();
        surface
    };
    f.roundtrip(id1);
    {
        let layer = f.client(id1).layer(&layer_surface);
        layer.attach_new_buffer();
        layer.set_size(100, 100);
        layer.ack_last_and_commit();
    }
    f.double_roundtrip(id1);
    {
        let layer = f.client(id1).layer(&layer_surface);
        layer.set_configure_props(LayerConfigureProps {
            kb_interactivity: Some(KeyboardInteractivity::OnDemand),
            ..Default::default()
        });
        layer.commit();
    }
    f.double_roundtrip(id1);

    // The layer surface never received keyboard focus.
    assert_eq!(f.client(id1).state.format_recent_keyboard_events(&layer_surface), "");

    // The layer passes can_receive_keyboard_focus(), so the popup grab is handed out with a
    // keyboard grab.
    let popup_surface = create_grabbed_popup(&mut f, id1, &layer_surface);

    // The popup takes keyboard focus on the first key press.
    send_key(&mut f, "LatQ", true);
    send_key(&mut f, "LatQ", false);
    f.double_roundtrip(id1);
    let events = f.client(id1).state.format_recent_keyboard_events(&popup_surface);
    assert!(events.contains("enter"));
    assert!(events.contains("key pressed"));

    // Destroy the popup while the layer surface stays mapped. Only the xdg_popup and the
    // xdg_surface die; the popup's wl_surface stays alive (destroying a keyboard-focused
    // wl_surface risks a client-side "Unknown object" protocol error).
    f.client(id1).popup(&popup_surface).destroy();
    f.double_roundtrip(id1);

    // The keyboard is not left on the popup surface nor restored to the popup root: it is back
    // on the window.
    assert_eq!(keyboard_focus_surface(&mut f, id1), Some(s1.clone()));

    // Drain the focus-change events from the repair.
    f.client(id1).state.format_recent_keyboard_events(&s1);
    f.client(id1).state.format_recent_keyboard_events(&layer_surface);
    f.client(id1).state.format_recent_keyboard_events(&popup_surface);

    // The next key lands on the window.
    send_key(&mut f, "LatQ", true);
    send_key(&mut f, "LatQ", false);
    f.roundtrip(id1);
    assert!(f.client(id1).state.format_recent_keyboard_events(&s1).contains("key pressed"));
    assert_eq!(f.client(id1).state.format_recent_keyboard_events(&layer_surface), "");
    assert_eq!(f.client(id1).state.format_recent_keyboard_events(&popup_surface), "");
}
