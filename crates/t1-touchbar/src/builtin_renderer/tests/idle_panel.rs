use super::*;

#[test]
fn idle_panel_dims_then_goes_dark_and_wakes_without_pressing() {
    let mut session = session();
    session.advance_idle(Duration::ZERO);
    session.render().expect("render stock frame");
    let stock = session.frame.as_mut_slice().to_vec();
    assert!(stock.iter().any(|byte| *byte > 0));

    // the desktop has been idle for long, but the bar was just touched
    let idle = DesktopState {
        capabilities: DesktopCapabilities::DISPLAY_POWER,
        idle: IdleLevel::Off,
        ..DesktopState::default()
    };
    session.set_desktop_state(idle).expect("apply desktop idle");
    session.advance_idle(Duration::from_secs(30));
    assert_eq!(session.panel, IdleLevel::Active);

    session.dirty = false;
    session.advance_idle(Duration::from_secs(61));
    assert_eq!(session.panel, IdleLevel::Dim);
    assert!(session.dirty);
    session.render().expect("render dimmed frame");
    let dimmed = session.frame.as_mut_slice().to_vec();
    assert!(dimmed.iter().zip(&stock).all(|(dim, full)| u16::from(*dim) * 255 <= u16::from(*full) * 77 + 255));
    assert!(dimmed.iter().any(|byte| *byte > 0));

    session.advance_idle(Duration::from_secs(181));
    assert_eq!(session.panel, IdleLevel::Off);
    session.render().expect("render dark frame");
    assert!(session.frame.as_mut_slice().iter().all(|byte| *byte == 0));

    // a touch on the dark panel lights it and presses nothing
    session.now = Duration::from_secs(200);
    let outcome = session
        .observe_input(input(1, false, vec![contact(1, 5, 10)]))
        .expect("observe contact on dark panel");
    assert!(outcome.actions.is_empty());
    assert_eq!(session.input.pressed(), None);
    assert_eq!(session.panel, IdleLevel::Active);
    let outcome = session
        .observe_input(input(2, false, Vec::new()))
        .expect("observe release");
    assert!(outcome.actions.is_empty());
}

#[test]
fn idle_levels_follow_the_thresholds() {
    assert_eq!(IdleLevel::after(Duration::from_secs(59)), IdleLevel::Active);
    assert_eq!(IdleLevel::after(Duration::from_secs(60)), IdleLevel::Dim);
    assert_eq!(IdleLevel::after(Duration::from_secs(180)), IdleLevel::Off);
}
