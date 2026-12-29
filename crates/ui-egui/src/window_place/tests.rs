use super::*;

const SCREEN: [f32; 2] = [2560.0, 1440.0];

fn window(size: [f32; 2]) -> Seen {
    Seen { size: Some(size), screen: Some(SCREEN), ..Default::default() }
}

fn place(size: [f32; 2], zoomed: bool) -> WindowPlace {
    WindowPlace { size, zoomed }
}

/// Given a window that is resized and comes to rest, when it is watched, then its new size
/// is remembered once it has rested for a moment, and none of the sizes it passed through.
#[test]
fn a_window_is_remembered_at_the_size_it_comes_to_rest_at() {
    for live in [true, false] {
        let mut watch = WindowWatch::told_live(live);
        let mut remembered = None;
        for (i, width) in [1000.0, 1100.0, 1200.0, 1300.0].into_iter().enumerate() {
            remembered = watch.note(remembered, &window([width, 800.0]), i as f64 * 0.1);
            assert_eq!(remembered, None, "passing through {width}");
            assert!(watch.waits(i as f64 * 0.1).is_some(), "and the app looks again");
        }
        remembered = watch.note(remembered, &window([1300.0, 800.0]), 0.5);
        assert_eq!(remembered, None, "not yet at rest");
        // (it has been this size since 0.3: the app looks again just after 0.8)
        let wait = watch.waits(0.5).map(|w| w.as_secs_f64()).unwrap();
        assert!((wait - 0.35).abs() < 1e-6, "{wait}");
        remembered = watch.note(remembered, &window([1300.0, 800.0]), 0.9);
        assert_eq!(remembered, Some(place([1300.0, 800.0], false)));
        assert!(watch.waits(0.9).is_none());
        // as it is: nothing to wait for
        assert_eq!(watch.note(remembered, &window([1300.0, 800.0]), 5.0), remembered);
        assert!(watch.waits(5.0).is_none());
    }
}

/// Given a window at rest that is zoomed (the top bar double-clicked), when it is watched
/// where the window system says so, then it is remembered as zoomed at once, with the size
/// it had before, though it grew through other sizes on the way; un-zoomed, it is no longer
/// zoomed at once and keeps that size.
#[test]
fn a_zoomed_window_keeps_the_size_it_goes_back_to() {
    let mut watch = WindowWatch::told_live(true);
    let rest = place([1300.0, 800.0], false);
    let mut remembered = Some(rest);
    for (i, width) in [1600.0, 2000.0, 2400.0].into_iter().enumerate() {
        remembered = watch.note(remembered, &window([width, 1300.0]), 10.0 + i as f64 * 0.05);
        assert_eq!(remembered, Some(rest));
    }
    let zoomed = Seen { zoomed: true, ..window([2560.0, 1412.0]) };
    remembered = watch.note(remembered, &zoomed, 10.2);
    assert_eq!(remembered, Some(place([1300.0, 800.0], true)));
    assert_eq!(watch.note(remembered, &zoomed, 30.0), Some(place([1300.0, 800.0], true)), "however long it stays zoomed");
    assert!(watch.waits(30.0).is_none());
    remembered = watch.note(remembered, &window([2000.0, 1100.0]), 31.0);
    assert_eq!(remembered, Some(rest), "no longer zoomed, and the size it had");
    assert_eq!(watch.note(remembered, &window([1300.0, 800.0]), 31.2), Some(rest));
    // zoomed before anything was remembered: it opens zoomed, and goes back to the usual size
    assert_eq!(WindowWatch::told_live(true).note(None, &zoomed, 0.0), Some(place(DEFAULT_SIZE, true)));
    // the system's word is the answer there: a window as large as its screen is a window
    assert_eq!(WindowWatch::told_live(true).note(Some(rest), &window([2560.0, 1335.0]), 0.0).map(|p| p.zoomed), Some(false));
}

/// Given macOS, where the window system says whether the window is zoomed only as it opens
/// and when the app zooms it itself: when a window that opened zoomed is resized by its edge,
/// then it is a window again, remembered at the size it was given, though the system's word
/// still says zoomed; zoomed once more, it is zoomed.
#[test]
fn a_zoomed_window_resized_by_its_edge_is_a_window_again_where_the_system_does_not_say() {
    let mut watch = WindowWatch::told_live(false);
    let rest = place([1300.0, 800.0], true);
    let zoomed = Seen { zoomed: true, ..window([2560.0, 1335.0]) };
    let mut remembered = watch.note(Some(rest), &zoomed, 0.0);
    assert_eq!(remembered, Some(rest));
    assert!(watch.waits(0.0).is_some(), "the size it is zoomed at is still to be seen at rest");
    remembered = watch.note(remembered, &zoomed, 0.6);
    assert_eq!(remembered, Some(rest));
    assert!(watch.waits(0.6).is_none());
    assert_eq!(watch.note(remembered, &zoomed, 60.0), Some(rest), "however long it stays zoomed");
    // (a size goes through the screen's pixels and back: a point off is the same size)
    assert_eq!(watch.note(remembered, &Seen { zoomed: true, ..window([2559.0, 1336.0]) }, 60.5), Some(rest));
    // its right edge dragged in a little, far less than a Dock is wide; the word is unchanged
    let dragged = Seen { zoomed: true, ..window([2500.0, 1335.0]) };
    remembered = watch.note(remembered, &dragged, 61.0);
    assert_eq!(remembered, Some(place([1300.0, 800.0], false)), "not zoomed any more");
    remembered = watch.note(remembered, &dragged, 61.6);
    assert_eq!(remembered, Some(place([2500.0, 1335.0], false)), "and at the size it was given");
    assert!(watch.waits(61.6).is_none());
    // zoomed again from the Window menu: back at the size it is zoomed at
    assert_eq!(watch.note(remembered, &zoomed, 70.0), Some(place([2500.0, 1335.0], true)));
}

/// Given macOS, when the app zooms the window itself (the top bar double-clicked), then the
/// system says so at once and the window is zoomed through all the sizes it grows through,
/// with the size it had, wherever the Dock is; un-zoomed the same way, it is a window again
/// at that size.
#[test]
fn a_window_the_app_zooms_is_zoomed_at_once_where_the_system_does_not_say() {
    let mut watch = WindowWatch::told_live(false);
    let rest = place([1300.0, 800.0], false);
    let mut remembered = watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
    // (a Dock at the left: zoomed, the window is narrower than its screen)
    for (i, width) in [1300.0, 1700.0, 2100.0, 2410.0].into_iter().enumerate() {
        remembered = watch.note(remembered, &Seen { zoomed: true, ..window([width, 1415.0]) }, 1.0 + i as f64 * 0.05);
        assert_eq!(remembered, Some(place([1300.0, 800.0], true)), "growing through {width}");
    }
    remembered = watch.note(remembered, &Seen { zoomed: true, ..window([2410.0, 1415.0]) }, 2.0);
    assert_eq!(remembered, Some(place([1300.0, 800.0], true)));
    assert!(watch.waits(2.0).is_none());
    for (i, width) in [2100.0, 1700.0, 1300.0].into_iter().enumerate() {
        remembered = watch.note(remembered, &window([width, 800.0]), 3.0 + i as f64 * 0.05);
        assert_eq!(remembered, Some(rest), "shrinking through {width}");
    }
    assert!(watch.waits(3.1).is_none(), "back at the size it had: nothing to wait for");
}

/// Given macOS and a window zoomed from the Window menu (the system's word stays "not
/// zoomed"), when it is seen to come to fill its screen from side to side, then it is zoomed,
/// with the size it had, and zoomed back it is a window at that size again. A window that
/// only grows large is not zoomed, on any screen.
#[test]
fn a_window_that_comes_to_fill_its_screen_is_zoomed_where_the_system_does_not_say() {
    let rest = place([1300.0, 800.0], false);
    // a window of 1300 × 800 on `screen` that is next seen at `size`
    let zoomed_on = |screen: [f32; 2], size: [f32; 2]| {
        let mut watch = WindowWatch::told_live(false);
        let seen = |size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), ..Default::default() };
        watch.note(Some(rest), &seen([1300.0, 800.0]), 0.0);
        watch.note(Some(rest), &seen(size), 0.2).map(|p| p.zoomed)
    };
    // under the menu bar, with the Dock hidden, small, or as large as it gets
    for (screen, size) in [
        ([2560.0, 1440.0], [2560.0, 1415.0]),
        ([2560.0, 1440.0], [2560.0, 1335.0]),
        ([2560.0, 1440.0], [2559.0, 1335.0]),
        ([1728.0, 1117.0], [1728.0, 1084.0]),
        ([1512.0, 982.0], [1512.0, 794.0]),
    ] {
        assert_eq!(zoomed_on(screen, size), Some(true), "{size:?} on {screen:?}");
    }
    // the usual size on a laptop's screen, windows sized by hand to nearly the screen, one
    // that is a little narrower than it, and one as wide as it and far from as tall
    for (screen, size) in [
        ([1728.0, 1117.0], DEFAULT_SIZE),
        ([1710.0, 1107.0], DEFAULT_SIZE),
        ([1512.0, 982.0], [1400.0, 820.0]),
        ([1470.0, 956.0], [1340.0, 780.0]),
        ([2560.0, 1440.0], [2430.0, 1270.0]),
        ([2560.0, 1440.0], [2300.0, 1200.0]),
        ([2560.0, 1440.0], [2550.0, 1415.0]),
        ([2560.0, 1440.0], [2560.0, 1190.0]),
    ] {
        assert_eq!(zoomed_on(screen, size), Some(false), "{size:?} on {screen:?}");
    }
    let mut watch = WindowWatch::told_live(false);
    let filling = window([2560.0, 1335.0]);
    let mut remembered = watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
    remembered = watch.note(remembered, &window([2000.0, 1100.0]), 0.9);
    remembered = watch.note(remembered, &filling, 1.0);
    assert_eq!(remembered, Some(place([1300.0, 800.0], true)));
    assert_eq!(watch.note(remembered, &filling, 9.0), remembered, "and its own size is not written over");
    remembered = watch.note(remembered, &window([1900.0, 1000.0]), 10.0);
    assert_eq!(remembered, Some(rest), "zoomed back: a window, at the size it had");
    assert_eq!(watch.note(remembered, &window([1300.0, 800.0]), 10.2), Some(rest));
    assert!(watch.waits(10.2).is_none());
    // not told apart: zoomed from the Window menu beside a Dock at the side, it is remembered
    // as a window of that size
    let mut watch = WindowWatch::told_live(false);
    let beside_a_dock = window([2410.0, 1415.0]);
    watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
    watch.note(Some(rest), &beside_a_dock, 0.3);
    assert_eq!(watch.note(Some(rest), &beside_a_dock, 0.9), Some(place([2410.0, 1415.0], false)));
    // without a screen's size to go by, the system's word is all there is
    let no_screen = Seen { size: Some([2560.0, 1335.0]), screen: None, zoomed: true, ..Default::default() };
    assert_eq!(WindowWatch::told_live(false).note(Some(rest), &no_screen, 0.0), Some(place([1300.0, 800.0], true)));
}

/// Given macOS and a window that was left as wide as its screen and a little shorter (its
/// lower edge dragged up after a zoom), when the app opens it at that size, then it is a
/// window of that size, launch after launch: filling the screen is no sign of a zoom unless
/// the window was seen to come to it. Dragged shorter still, it is remembered at that.
#[test]
fn a_window_that_opens_as_wide_as_its_screen_is_a_window_where_the_system_does_not_say() {
    for (screen, size) in [([1728.0, 1117.0], [1728.0, 1054.0]), ([1512.0, 982.0], [1512.0, 760.0]), ([3440.0, 1440.0], [3440.0, 1200.0])] {
        let left = place(size, false);
        let seen = |size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), ..Default::default() };
        let mut watch = WindowWatch::told_live(false);
        for frame in 0..5 {
            assert_eq!(watch.note(Some(left), &seen(size), f64::from(frame) * 0.3), Some(left), "{size:?} on {screen:?}");
        }
        let shorter = [size[0], size[1] - 20.0];
        watch.note(Some(left), &seen(shorter), 2.0);
        assert_eq!(watch.note(Some(left), &seen(shorter), 2.6), Some(place(shorter, false)));
    }
    // the same after a double-click on the top bar that changed nothing (the system's word was
    // stale, and is now "not zoomed"): still the window it is
    let mut watch = WindowWatch::told_live(false);
    let screen = [1728.0, 1117.0];
    let left = place([1728.0, 1054.0], false);
    watch.note(Some(left), &Seen { size: Some(left.size), screen: Some(screen), zoomed: true, ..Default::default() }, 0.0);
    watch.note(Some(left), &Seen { size: Some(left.size), screen: Some(screen), zoomed: true, ..Default::default() }, 1.0);
    // (taken for zoomed on the system's word, until that word is taken back)
    let unsaid = Seen { size: Some(left.size), screen: Some(screen), zoomed: false, ..Default::default() };
    assert_eq!(watch.note(Some(left), &unsaid, 2.0), Some(left));
    assert_eq!(watch.note(Some(left), &unsaid, 9.0), Some(left));
}

/// Given macOS and a zoomed window, when it is zoomed back from the Window menu (or resized by
/// its edge) before it was ever seen at rest, then it is a window at once, and the size it
/// comes to rest at is the window's, not taken for the size it is zoomed at.
#[test]
fn a_window_zoomed_back_at_once_is_a_window_where_the_system_does_not_say() {
    let mut watch = WindowWatch::told_live(false);
    let rest = place([1240.0, 820.0], true);
    let mut remembered = watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, 0.0);
    assert_eq!(remembered, Some(rest));
    for (i, width) in [2200.0, 1700.0, 1240.0, 1240.0, 1240.0].into_iter().enumerate() {
        remembered = watch.note(remembered, &Seen { zoomed: true, ..window([width, 820.0]) }, 0.3 + i as f64 * 0.05);
        assert_eq!(remembered, Some(place([1240.0, 820.0], false)), "{width}");
    }
    assert_eq!(watch.note(remembered, &Seen { zoomed: true, ..window([1240.0, 820.0]) }, 60.0), Some(place([1240.0, 820.0], false)));
    assert!(watch.waits(60.0).is_none());
}

/// Given macOS and a zoomed window, when its screen changes (the display unplugged, another
/// resolution) and it is fitted to the new one, then it is still zoomed and keeps the size
/// it goes back to. Moved to a larger screen that it does not fill, it is a window.
#[test]
fn a_zoomed_window_is_still_zoomed_on_another_screen_where_the_system_does_not_say() {
    for said in [true, false] {
        let rest = place([1240.0, 820.0], false);
        let on = |screen: [f32; 2], size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), zoomed: said, ..Default::default() };
        let mut watch = WindowWatch::told_live(false);
        let mut remembered = watch.note(Some(rest), &on([2560.0, 1440.0], [1240.0, 820.0]), 0.0);
        if said {
            // (the system's word as the window opened: a window; the app zooms it later)
            remembered = watch.note(remembered, &Seen { zoomed: false, ..on([2560.0, 1440.0], [1240.0, 820.0]) }, 0.0);
        }
        for now in [1.0, 2.0] {
            remembered = watch.note(remembered, &on([2560.0, 1440.0], [2560.0, 1415.0]), now);
        }
        assert_eq!(remembered, Some(place([1240.0, 820.0], true)), "said: {said}");
        for now in [10.0, 10.6, 60.0] {
            remembered = watch.note(remembered, &on([1728.0, 1117.0], [1728.0, 1084.0]), now);
            assert_eq!(remembered, Some(place([1240.0, 820.0], true)), "on the smaller screen at {now}, said: {said}");
        }
        assert!(watch.waits(60.0).is_none());
        // dragged over to a screen it does not fill
        remembered = watch.note(remembered, &on([3440.0, 1440.0], [1728.0, 1084.0]), 70.0);
        assert_eq!(remembered.map(|p| p.zoomed), Some(false), "said: {said}");
    }
    // seen zoomed in one frame only, and fitted to another screen long after: it had rested
    let mut watch = WindowWatch::told_live(false);
    let rest = place([1240.0, 820.0], true);
    watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, 0.0);
    let fitted = Seen { size: Some([1728.0, 1084.0]), screen: Some([1728.0, 1117.0]), zoomed: true, ..Default::default() };
    assert_eq!(watch.note(Some(rest), &fitted, 5.0), Some(rest));
}

/// Given a size the window has not rested at yet, when the window goes full screen or is
/// minimized, or reports no size, then nothing waits (the app is not woken again and again
/// for as long as that lasts), and back as a window its size is seen afresh.
#[test]
fn nothing_waits_while_the_window_is_full_screen_or_minimized() {
    let rest = place([1300.0, 800.0], false);
    for live in [true, false] {
        for away in
            [Seen { full_screen: true, ..window(SCREEN) }, Seen { minimized: true, ..window([160.0, 28.0]) }, Seen { size: None, ..window(SCREEN) }]
        {
            let mut watch = WindowWatch::told_live(live);
            watch.note(Some(rest), &window([1500.0, 900.0]), 1.0);
            assert!(watch.waits(1.0).is_some());
            assert_eq!(watch.note(Some(rest), &away, 1.1), Some(rest));
            assert!(watch.waits(1.1).is_none(), "{away:?}");
            assert_eq!(watch.note(Some(rest), &away, 900.0), Some(rest));
            assert!(watch.waits(900.0).is_none(), "{away:?}");
            assert_eq!(watch.note(Some(rest), &window([1500.0, 900.0]), 901.0), Some(rest));
            let mut remembered = Some(rest);
            for now in [902.2, 902.8] {
                remembered = watch.note(remembered, &window([1500.0, 900.0]), now);
            }
            assert_eq!(remembered, Some(place([1500.0, 900.0], false)), "{away:?}");
            assert!(watch.waits(902.8).is_none());
        }
    }
    // (macOS: the same of a zoomed window's size that was still to be seen at rest)
    for away in [Seen { full_screen: true, zoomed: true, ..window(SCREEN) }, Seen { size: None, zoomed: true, ..window(SCREEN) }] {
        let mut watch = WindowWatch::told_live(false);
        watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1335.0]) }, 0.0);
        assert!(watch.waits(0.0).is_some());
        watch.note(Some(rest), &away, 0.1);
        assert!(watch.waits(0.1).is_none(), "{away:?}");
    }
}

/// Given a zoomed window that was full screen, when it leaves full screen, then for a moment
/// it is not looked at (the system animates the way back, at sizes that are neither the
/// window's nor the zoomed one), the app looks again once that is over, and the window is
/// zoomed with the size it goes back to, as before.
#[test]
fn a_window_that_has_just_left_full_screen_is_not_looked_at() {
    for live in [true, false] {
        let mut watch = WindowWatch::told_live(live);
        let rest = place([1240.0, 820.0], true);
        let zoomed = Seen { zoomed: true, ..window([2560.0, 1415.0]) };
        for now in [0.0, 1.0] {
            assert_eq!(watch.note(Some(rest), &zoomed, now), Some(rest));
        }
        assert_eq!(watch.note(Some(rest), &Seen { full_screen: true, zoomed: true, ..window(SCREEN) }, 5.0), Some(rest));
        // on the way back the system no longer says "full screen", nor "zoomed" where its word is live
        for now in [9.0, 9.3, 9.6, 9.9] {
            assert_eq!(watch.note(Some(rest), &Seen { zoomed: !live, ..window(SCREEN) }, now), Some(rest), "at {now}");
            let wait = watch.waits(now).map(|w| w.as_secs_f64()).unwrap();
            assert!((wait - (10.05 - now)).abs() < 1e-6, "at {now}: looks again after the moment, {wait}");
        }
        assert_eq!(watch.note(Some(rest), &zoomed, 10.1), Some(rest));
        assert_eq!(watch.note(Some(rest), &zoomed, 11.0), Some(rest));
        assert!(watch.waits(11.0).is_none());
    }
}

/// Given macOS and a window dragged by its corner, when it reaches the screen's width and is
/// then dragged on, taller and little by little narrower again, and left narrower than the
/// screen, then it is a window at the size it was left at: a zoom only grows on its way, so
/// what gets narrower again is somebody's hand.
#[test]
fn a_window_dragged_wide_and_narrower_again_is_a_window_where_the_system_does_not_say() {
    for per_frame in [1.0, 1.4] {
        let screen = [1728.0, 1117.0];
        let seen = |size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), ..Default::default() };
        let rest = place([1600.0, 950.0], false);
        let mut watch = WindowWatch::told_live(false);
        let mut remembered = watch.note(Some(rest), &seen(rest.size), 0.0);
        let mut size = [1728.0, 950.0];
        let mut now = 1.0;
        for _ in 0..40 {
            remembered = watch.note(remembered, &seen(size), now);
            size = [size[0] - per_frame, size[1] + 3.0];
            now += 1.0 / 60.0;
        }
        for _ in 0..3 {
            remembered = watch.note(remembered, &seen(size), now);
            now += 0.3;
        }
        assert_eq!(remembered, Some(place(size, false)), "{per_frame} pt narrower a frame");
    }
    // a zoomed window whose edge is dragged in slowly: a window once it is no longer the size it was zoomed at
    let mut watch = WindowWatch::told_live(false);
    let rest = place([1300.0, 800.0], true);
    for now in [0.0, 1.0] {
        watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1335.0]) }, now);
    }
    let mut remembered = Some(rest);
    for frame in 1..=10 {
        remembered = watch.note(remembered, &Seen { zoomed: true, ..window([2560.0 - frame as f32, 1335.0]) }, 2.0 + f64::from(frame) / 60.0);
    }
    assert_eq!(remembered.map(|p| p.zoomed), Some(false), "ten points narrower, a point at a time");
    // and one whose lower edge is dragged up a little: it still fills its screen, and is a window
    let mut watch = WindowWatch::told_live(false);
    for now in [0.0, 1.0] {
        watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, now);
    }
    let shorter = Seen { zoomed: true, ..window([2560.0, 1385.0]) };
    watch.note(Some(rest), &shorter, 2.0);
    assert_eq!(watch.note(Some(rest), &shorter, 2.6), Some(place([2560.0, 1385.0], false)));
}

/// Given macOS and a window that opened zoomed, when its edge is dragged in before it was
/// seen at rest (one side only gets smaller), or it is carried to a larger screen in that
/// moment, then it is a window; and a frame without the screen's size costs a zoomed window
/// nothing.
#[test]
fn a_zoomed_window_changed_before_it_rested_is_a_window_where_the_system_does_not_say() {
    let rest = place([1240.0, 820.0], true);
    let zoomed = Seen { zoomed: true, ..window([2560.0, 1415.0]) };
    for at in [0.1, 0.3] {
        let mut watch = WindowWatch::told_live(false);
        watch.note(Some(rest), &zoomed, 0.0);
        let dragged = Seen { zoomed: true, ..window([2000.0, 1415.0]) };
        assert_eq!(watch.note(Some(rest), &dragged, at), Some(place([1240.0, 820.0], false)), "dragged at {at}");
        assert_eq!(watch.note(Some(rest), &dragged, at + 0.6), Some(place([2000.0, 1415.0], false)));
    }
    // carried to a larger screen, as large as it is, a moment after it opened: no frame came in between
    for at in [0.2, 0.52, 0.9] {
        let mut watch = WindowWatch::told_live(false);
        watch.note(Some(rest), &zoomed, 0.0);
        let carried = Seen { size: Some([2560.0, 1415.0]), screen: Some([5120.0, 2880.0]), zoomed: true, ..Default::default() };
        assert_eq!(watch.note(Some(rest), &carried, at).map(|p| p.zoomed), Some(false), "carried at {at}");
    }
    // the screen's size missing for a frame
    let mut watch = WindowWatch::told_live(false);
    for now in [0.0, 1.0] {
        watch.note(Some(rest), &zoomed, now);
    }
    assert_eq!(watch.note(Some(rest), &Seen { screen: None, ..zoomed }, 2.0), Some(rest));
    assert_eq!(watch.note(Some(rest), &zoomed, 2.1), Some(rest));
}

/// Given macOS and a window that opened zoomed and was then resized by hand (the system's
/// word still says zoomed), when it goes full screen and back, or reports no size for a
/// frame, then it is still the window it was: what was made out of it is not let go of for
/// the system's old word.
#[test]
fn a_window_made_out_is_not_taken_for_zoomed_again_on_the_systems_old_word() {
    for away in [Seen { full_screen: true, zoomed: true, ..window(SCREEN) }, Seen { size: None, zoomed: true, ..window(SCREEN) }] {
        let mut watch = WindowWatch::told_live(false);
        let rest = place([1240.0, 820.0], true);
        for now in [0.0, 1.0] {
            watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, now);
        }
        let dragged = Seen { zoomed: true, ..window([1500.0, 900.0]) };
        let mut remembered = watch.note(Some(rest), &dragged, 2.0);
        remembered = watch.note(remembered, &dragged, 2.6);
        assert_eq!(remembered, Some(place([1500.0, 900.0], false)));
        remembered = watch.note(remembered, &away, 5.0);
        for now in [8.0, 8.6, 9.2, 30.0] {
            remembered = watch.note(remembered, &dragged, now);
            assert_eq!(remembered, Some(place([1500.0, 900.0], false)), "{away:?} at {now}");
        }
    }
}

/// Given a platform where the system says whether the window is maximized, when a window
/// grows until it fills its screen, then it is a window all the same: only the system's
/// word counts there. And the watch the app makes goes by that word everywhere but on macOS.
#[test]
fn where_the_system_says_only_its_word_counts() {
    let rest = place([1300.0, 800.0], false);
    let mut watch = WindowWatch::told_live(true);
    let mut remembered = Some(rest);
    for (i, size) in [[1300.0, 800.0], [2000.0, 1100.0], [2560.0, 1335.0], [2560.0, 1335.0], [2560.0, 1335.0]].into_iter().enumerate() {
        remembered = watch.note(remembered, &window(size), i as f64 * 0.4);
        assert_eq!(remembered.map(|p| p.zoomed), Some(false));
    }
    assert_eq!(remembered, Some(place([2560.0, 1335.0], false)));
    // the app's own watch: opened zoomed and then seen at a hand size, the system's word unchanged
    let mut watch = WindowWatch::default();
    for now in [0.0, 1.0] {
        watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1335.0]) }, now);
    }
    let zoomed = watch.note(Some(rest), &Seen { zoomed: true, ..window([1500.0, 900.0]) }, 2.0).map(|p| p.zoomed);
    assert_eq!(zoomed, Some(!cfg!(target_os = "macos")), "macOS goes by the size, the others by the word");
}

/// Given a window that left full screen a moment ago, when it is minimized or goes full
/// screen again, then nothing waits; and a window that covers its screen altogether (full
/// screen, though nothing says so) is not remembered as a size, however long it stays.
#[test]
fn nothing_waits_when_a_window_just_back_from_full_screen_goes_away_again() {
    let rest = place([1300.0, 800.0], false);
    for live in [true, false] {
        for away in [Seen { minimized: true, ..window([160.0, 28.0]) }, Seen { full_screen: true, ..window(SCREEN) }] {
            let mut watch = WindowWatch::told_live(live);
            watch.note(Some(rest), &Seen { full_screen: true, ..window(SCREEN) }, 1.0);
            watch.note(Some(rest), &window([1300.0, 800.0]), 2.0);
            assert!(watch.waits(2.0).is_some(), "the moment after full screen");
            for now in [2.1, 2.7, 60.0] {
                assert_eq!(watch.note(Some(rest), &away, now), Some(rest));
                assert!(watch.waits(now).is_none(), "{away:?} at {now}");
            }
        }
        let mut watch = WindowWatch::told_live(live);
        watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
        for now in [1.0, 1.6, 2.2, 60.0] {
            // (where the system does not say, a window that comes to cover its screen is zoomed)
            assert_eq!(watch.note(Some(rest), &window(SCREEN), now).map(|p| p.size), Some(rest.size), "covering its screen at {now}");
        }
        assert!(watch.waits(60.0).is_none());
    }
}

/// Given a window smaller than the app's smallest (a window manager that does not keep to
/// it, a script), when it rests, then the smallest size is remembered, once: what is
/// remembered and what is seen agree from then on, and nothing waits.
#[test]
fn a_window_smaller_than_the_smallest_is_remembered_once() {
    for live in [true, false] {
        let mut watch = WindowWatch::told_live(live);
        let small = window([640.0, 700.0]);
        let mut remembered = watch.note(Some(place([1300.0, 800.0], false)), &small, 0.0);
        remembered = watch.note(remembered.and_then(WindowPlace::checked), &small, 0.6);
        assert_eq!(remembered, Some(place([MIN_SIZE[0], 700.0], false)));
        for frame in 0..20 {
            let now = 1.0 + f64::from(frame) * 0.1;
            assert_eq!(watch.note(remembered.and_then(WindowPlace::checked), &small, now), remembered);
            assert!(watch.waits(now).is_none(), "frame {frame}");
        }
    }
}

/// Full screen and a minimized window are not sizes to open at: nothing is remembered of
/// them. Nor of a window that reports no size.
#[test]
fn full_screen_and_minimized_windows_are_not_remembered() {
    let rest = place([1300.0, 800.0], false);
    for seen in [
        Seen { full_screen: true, ..window(SCREEN) },
        Seen { full_screen: true, zoomed: true, ..window(SCREEN) },
        Seen { minimized: true, ..window([160.0, 28.0]) },
        Seen { size: None, ..window([0.0, 0.0]) },
    ] {
        for live in [true, false] {
            let mut watch = WindowWatch::told_live(live);
            assert_eq!(watch.note(Some(rest), &seen, 0.0), Some(rest), "{seen:?}");
            assert_eq!(watch.note(Some(rest), &seen, 5.0), Some(rest), "{seen:?}");
            assert_eq!(watch.at_exit(Some(rest), 6.0), Some(rest));
        }
    }
}

/// Given a window that was resized, when the app quits before the size has rested its
/// moment, then the size is remembered if the window had been let go of, and not if it was
/// still changing with every frame (a zoom the system was animating).
#[test]
fn a_size_the_window_rested_at_is_remembered_when_the_app_quits() {
    let rest = place([1300.0, 800.0], false);
    let mut watch = WindowWatch::told_live(true);
    watch.note(Some(rest), &window([1500.0, 900.0]), 1.0);
    assert_eq!(watch.at_exit(Some(rest), 1.3), Some(place([1500.0, 900.0], false)));
    assert_eq!(watch.at_exit(Some(rest), 9.0), Some(rest), "said once");
    let mut watch = WindowWatch::told_live(true);
    watch.note(Some(rest), &window([1500.0, 900.0]), 1.00);
    watch.note(Some(rest), &window([1700.0, 1000.0]), 1.02);
    assert_eq!(watch.at_exit(Some(rest), 1.04), Some(rest), "a size it was passing through");
    assert_eq!(WindowWatch::told_live(true).at_exit(None, 3.0), None);
}

/// What egui holds of the window is read in the system's points: a size every platform
/// reports (the rectangle the app draws in), brought back from the interface's own scale.
#[test]
fn the_window_is_seen_in_the_systems_points() {
    use egui::{Rect, ViewportInfo, pos2, vec2};
    // (the window with its frame on a screen left of the first: a place below zero is kept)
    let outer = Rect::from_min_size(pos2(-600.0, 20.0), vec2(658.0, 416.0));
    let info = ViewportInfo {
        monitor_size: Some(vec2(1280.0, 720.0)),
        outer_rect: Some(outer),
        maximized: Some(true),
        fullscreen: Some(false),
        ..Default::default()
    };
    let content = Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 400.0));
    // (the interface at twice its size: egui's points are half the system's)
    let seen = Seen::of(&info, content, 2.0);
    let outer = Some(Rect::from_min_size(pos2(-1200.0, 40.0), vec2(1316.0, 832.0)));
    assert_eq!(seen, Seen { size: Some([1300.0, 800.0]), screen: Some([2560.0, 1440.0]), outer, zoomed: true, full_screen: false, minimized: false });
    let away = ViewportInfo { maximized: Some(false), fullscreen: Some(true), minimized: Some(true), ..Default::default() };
    let seen = Seen::of(&away, content, 1.0);
    assert!(!seen.zoomed && seen.full_screen && seen.minimized);
    // nothing reported but the content (Wayland): the size is there all the same
    assert_eq!(Seen::of(&ViewportInfo::default(), content, 1.0).size, Some([650.0, 400.0]));
    // a scale or a size that is none
    assert_eq!(Seen::of(&info, content, f32::NAN).size, Some([650.0, 400.0]));
    assert_eq!(Seen::of(&info, Rect::NOTHING, 1.0).size, None);
    assert_eq!(Seen::of(&info, Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0)), 1.0).size, None);
}

/// What the settings hold is not trusted as it is: a size is brought within what a window can
/// be, and anything that is no window reads as nothing remembered, without an error (which
/// would have the whole settings file taken for damaged).
#[test]
fn what_was_remembered_is_checked_and_never_costs_the_other_settings() {
    #[derive(Deserialize, Debug, PartialEq)]
    struct Settings {
        #[serde(default, deserialize_with = "WindowPlace::lenient")]
        window: Option<WindowPlace>,
        other: u8,
    }
    let read = |window: &str| serde_json::from_str::<Settings>(&format!(r#"{{"window":{window},"other":7}}"#)).map(|s| s.window);
    assert_eq!(read(r#"{"size":[1300.0,800.0],"zoomed":true}"#).unwrap(), Some(place([1300.0, 800.0], true)));
    assert_eq!(read(r#"{"size":[1300,800]}"#).unwrap(), Some(place([1300.0, 800.0], false)));
    // (a place on the desktop, as a version that remembered one would write it, is passed over)
    assert_eq!(read(r#"{"size":[1300,800],"position":[40,60],"zoomed":false}"#).unwrap(), Some(place([1300.0, 800.0], false)));
    assert_eq!(read(r#"{"size":[200,100]}"#).unwrap().map(|p| p.size), Some(MIN_SIZE), "too small to be the app's window");
    for odd in [
        "null",
        "{}",
        r#""x""#,
        "5",
        "[]",
        "true",
        r#"{"size":[1,2,3]}"#,
        r#"{"size":[1]}"#,
        r#"{"size":"big"}"#,
        r#"{"size":[null,800]}"#,
        r#"{"size":[1300,800],"zoomed":1}"#,
        r#"{"size":[0,0]}"#,
        r#"{"size":[-5,800]}"#,
        r#"{"size":[1e39,800]}"#,
        r#"{"size":[99999,800]}"#,
    ] {
        assert_eq!(read(odd).unwrap(), None, "{odd}");
    }
    assert_eq!(serde_json::from_str::<Settings>(r#"{"other":7}"#).unwrap(), Settings { window: None, other: 7 }, "settings from before");
    // and what is written is read back
    let written = serde_json::to_string(&place([1300.5, 800.25], true)).unwrap();
    assert_eq!(read(&written).unwrap(), Some(place([1300.5, 800.25], true)));
    for size in [[f32::NAN, 800.0], [f32::INFINITY, 800.0], [0.5, 800.0]] {
        assert_eq!(place(size, false).checked(), None, "{size:?}");
    }
}

/// On Windows the window opens at its size and is maximized once it shows; a
/// window that says it is maximized but covers half its screen is restored and maximized again,
/// once; a window remembered larger than its screen is fitted to it.
#[test]
fn the_window_is_maximized_once_it_shows_and_again_if_it_only_says_so() {
    use egui::ViewportCommand as C;
    let mut s = StartPlace::new(true);
    assert!(s.step(&Seen::default(), 0.0, 1.0).is_empty(), "not shown yet");
    assert!(s.step(&window([1300.0, 800.0]), 0.0, 1.0).is_empty(), "a frame first");
    assert_eq!(s.step(&window([1300.0, 800.0]), 0.2, 1.0), vec![C::Maximized(true)]);
    assert!(s.step(&window([1300.0, 800.0]), 0.3, 1.0).is_empty(), "the system animates");
    // maximized in name, half the screen: once more
    let half = Seen { zoomed: true, ..window([1280.0, 1400.0]) };
    assert_eq!(s.step(&half, 1.0, 1.0), vec![C::Maximized(false), C::Maximized(true)]);
    let full = Seen { zoomed: true, ..window([2560.0, 1392.0]) };
    assert!(s.step(&full, 1.2, 1.0).is_empty());
    assert!(s.step(&full, 1.7, 1.0).is_empty() && s.done());
    assert_eq!(s.waits(), None);
    // it filled its screen the first time: nothing more
    let mut s = StartPlace::new(true);
    s.step(&window([1300.0, 800.0]), 0.0, 1.0);
    s.step(&window([1300.0, 800.0]), 0.2, 1.0);
    assert!(s.step(&full, 1.0, 1.0).is_empty() && s.done());
    // never more than one retry
    let mut s = StartPlace::new(true);
    s.step(&window([1300.0, 800.0]), 0.0, 1.0);
    s.step(&window([1300.0, 800.0]), 0.2, 1.0);
    assert_eq!(s.step(&half, 1.0, 1.0).len(), 2);
    assert!(s.step(&half, 2.0, 1.0).is_empty() && s.done());
    // not to be maximized: a window larger than its screen is fitted to it
    let mut s = StartPlace::new(false);
    let big = Seen { size: Some([3000.0, 2000.0]), screen: Some([1920.0, 1080.0]), ..Default::default() };
    assert_eq!(s.step(&big, 0.0, 1.0), vec![C::InnerSize(egui::vec2(1728.0, 972.0))]);
    assert!(s.done() && s.step(&big, 1.0, 1.0).is_empty());
    let mut s = StartPlace::new(false);
    assert!(s.step(&window([1300.0, 800.0]), 0.0, 1.0).is_empty() && s.done());
    // full screen or minimized: left alone
    let mut s = StartPlace::new(true);
    assert!(s.step(&Seen { full_screen: true, ..window([2560.0, 1440.0]) }, 1.0, 1.0).is_empty());
    // ... but not for ever: it stops asking for frames
    assert!(s.step(&Seen { full_screen: true, ..window([2560.0, 1440.0]) }, 6.5, 1.0).is_empty());
    assert!(s.done() && s.waits().is_none());
    // a window that never says its size or screen is given up on too
    let mut s = StartPlace::new(true);
    assert!(s.step(&Seen::default(), 0.0, 1.0).is_empty());
    assert!(s.step(&Seen::default(), 5.5, 1.0).is_empty() && s.done());
    // the interface zoomed 2×: the fitted size is asked for in its points, half the system's
    let mut s = StartPlace::new(false);
    // (its 900 × 560 minimum is 1800 × 1120 there, taller than the 1080 screen: lowered to the fitted size first)
    assert_eq!(s.step(&big, 0.0, 2.0), vec![C::MinInnerSize(egui::vec2(900.0, 540.0)), C::InnerSize(egui::vec2(900.0, 540.0))]);
}

/// A screen smaller than the window's minimum (800 × 600 beside a 900 pt minimum): the window is fitted within it
/// and the minimum is lowered to it, so it never asks for more than the screen (CodeRabbit on #2974).
#[test]
fn a_window_on_a_screen_smaller_than_its_minimum_fits_within_the_screen() {
    use egui::ViewportCommand as C;
    let mut s = StartPlace::new(false);
    let small = Seen { size: Some([900.0, 560.0]), screen: Some([800.0, 600.0]), ..Default::default() };
    assert_eq!(s.step(&small, 0.0, 1.0), vec![C::MinInnerSize(egui::vec2(800.0, 560.0)), C::InnerSize(egui::vec2(800.0, 560.0))]);
    // remembered maximized on that screen: the minimum is lowered before it is maximized, or it would stay wider
    let mut s = StartPlace::new(true);
    s.step(&small, 0.0, 1.0);
    assert_eq!(s.step(&small, 0.2, 2.0), vec![C::MinInnerSize(egui::vec2(400.0, 300.0)), C::Maximized(true)]);
    // a screen larger than the minimum, but not than the minimum the zoomed interface makes of it (CodeRabbit on #2974)
    let mut s = StartPlace::new(true);
    let laptop = Seen { size: Some([1100.0, 700.0]), screen: Some([1200.0, 800.0]), ..Default::default() };
    s.step(&laptop, 0.0, 2.0);
    assert_eq!(s.step(&laptop, 0.2, 2.0), vec![C::MinInnerSize(egui::vec2(600.0, 400.0)), C::Maximized(true)]);
    let mut s = StartPlace::new(false);
    let wide = Seen { size: Some([1600.0, 1000.0]), ..laptop };
    assert_eq!(s.step(&wide, 0.0, 2.0), vec![C::MinInnerSize(egui::vec2(600.0, 400.0)), C::InnerSize(egui::vec2(600.0, 400.0))]);
    // a screen the minimum fits on keeps the minimum
    let mut s = StartPlace::new(true);
    s.step(&window([1300.0, 800.0]), 0.0, 1.0);
    assert_eq!(s.step(&window([1300.0, 800.0]), 0.2, 1.0), vec![C::Maximized(true)]);
    let mut s = StartPlace::new(false);
    let big = Seen { size: Some([3000.0, 2000.0]), screen: Some([1920.0, 1080.0]), ..Default::default() };
    assert_eq!(s.step(&big, 0.0, 1.0), vec![C::InnerSize(egui::vec2(1728.0, 972.0))]);
}

/// eframe clamps a remembered 1600 × 1000 window to a 1280 × 720 screen before it is first seen: the remembered
/// size still has it fitted to 90 % of the screen, not left covering all of it (CodeRabbit on #2974).
#[test]
fn a_window_clamped_to_its_screen_before_it_shows_is_still_fitted() {
    use egui::ViewportCommand as C;
    let clamped = Seen { size: Some([1280.0, 720.0]), screen: Some([1280.0, 720.0]), ..Default::default() };
    let mut s = StartPlace::new(false).remembered(Some([1600.0, 1000.0]));
    assert_eq!(s.step(&clamped, 0.0, 1.0), vec![C::InnerSize(egui::vec2(1152.0, 648.0))]);
    // remembered within the screen: left as it is
    let mut s = StartPlace::new(false).remembered(Some([1200.0, 700.0]));
    assert!(s.step(&clamped, 0.0, 1.0).is_empty() && s.done());
}

/// The window a first launch (nothing remembered) ends with on `screen` at interface `zoom`, in system points: eframe
/// builds it at the default size, clamped to the screen, and the placement may resize it once.
fn first_window(screen: [f32; 2], zoom: f32) -> [f32; 2] {
    let clamped = [DEFAULT_SIZE[0].min(screen[0]), DEFAULT_SIZE[1].min(screen[1])];
    first_window_given(screen, clamped, zoom).0
}

/// The window a first launch ends with on `screen` at interface `zoom` when the system shows it at `given` (system
/// points), and the minimum it is left with (system points, `None` when not changed). eframe's first pass, before the
/// first paint and the show, sees it at the clamped default; the pass after the show (a slow first paint: 0.3 s later)
/// already sees what the system gave it, and decides nothing; the first pass a settle time after that decides.
fn first_window_given(screen: [f32; 2], given: [f32; 2], zoom: f32) -> ([f32; 2], Option<[f32; 2]>) {
    let built = [DEFAULT_SIZE[0].min(screen[0]), DEFAULT_SIZE[1].min(screen[1])];
    let mut s = StartPlace::new(false).remembered(None);
    let first = Seen { size: Some(built), screen: Some(screen), ..Default::default() };
    assert!(s.step(&first, 0.0, zoom).is_empty() && !s.done(), "decided before it showed: {screen:?} at {zoom}");
    let seen = Seen { size: Some(given), screen: Some(screen), ..Default::default() };
    assert!(s.step(&seen, 0.3, zoom).is_empty() && !s.done(), "decided as it showed: {screen:?} at {zoom}");
    let told = s.step(&seen, 0.3 + PLACE_AFTER_SECONDS, zoom);
    assert!(s.done(), "{screen:?} at {zoom}");
    // (asked in the interface's points, `zoom` times smaller than the system's)
    let min = told.iter().find_map(|c| if let egui::ViewportCommand::MinInnerSize(v) = c { Some([v.x * zoom, v.y * zoom]) } else { None });
    match told.iter().rev().find_map(|c| if let egui::ViewportCommand::InnerSize(v) = c { Some(*v) } else { None }) {
        Some(asked) => ([asked.x * zoom, asked.y * zoom], min),
        None => {
            assert!(told.is_empty(), "{told:?} with no resize on {screen:?} at {zoom}");
            (given, min)
        }
    }
}

/// A first window the system showed at a size other than the one it was built at (a work area above a dock or below
/// panels, a window manager's tile, a size the person dragged) is the system's answer: nothing is sent, whether that
/// size is smaller or larger than the room the app works out, and whatever side the minimum is on. The room is an
/// estimate, used only where the system has said nothing (review of #6963).
#[test]
fn a_first_window_the_system_sized_is_left_as_it_is() {
    // (screen, the size the system shows it at), system points
    let cases = [
        ([1440.0_f32, 900.0_f32], [1440.0_f32, 777.0_f32]),
        ([1440.0, 900.0], [1400.0, 780.0]),
        ([1470.0, 956.0], [1470.0, 819.0]),
        ([1680.0, 1050.0], [1600.0, 913.0]),
        ([1680.0, 1050.0], [1680.0, 1010.0]),
        ([1920.0, 1080.0], [960.0, 1040.0]),
        ([1920.0, 1080.0], [960.0, 1000.0]),
        ([1920.0, 1080.0], [700.0, 1040.0]),
        ([1920.0, 1080.0], [700.0, 500.0]),
        ([1366.0, 768.0], [1366.0, 712.0]),
        ([1366.0, 768.0], [800.0, 728.0]),
        ([1920.0, 1080.0], [1600.0, 400.0]),
        // (wider than built, by the system or a drag, at the built height)
        ([2048.0, 1000.0], [1700.0, 1000.0]),
    ];
    for zoom in [1.0_f32, 1.5] {
        for (screen, given) in cases {
            let (fit, lowered) = first_window_given(screen, given, zoom);
            assert!(fit == given && lowered.is_none(), "{given:?} on {screen:?} at {zoom} -> {fit:?}, minimum {lowered:?}");
        }
    }
    // a size the system gave before eframe's first pass (a compositor's first configure: a tile) is never grown to the
    // room, though the window keeps it from the first pass on
    let tile = Seen { size: Some([960.0, 1040.0]), screen: Some([1920.0, 1080.0]), ..Default::default() };
    let mut s = StartPlace::new(false).remembered(None);
    for now in [0.0, 0.3, 0.3 + PLACE_AFTER_SECONDS] {
        assert!(s.step(&tile, now, 1.0).is_empty(), "at {now}");
    }
    assert!(s.done());
    // nor is one larger than the room or the default shrunk to it, when the screen is known only once the window shows
    // (Wayland)
    let configured = [
        ([1366.0, 768.0], [1366.0, 694.0]),
        ([1920.0, 1080.0], [1920.0, 960.0]),
        ([1920.0, 1080.0], [1920.0, 1050.0]),
        ([1920.0, 1080.0], [1700.0, 1000.0]),
    ];
    for (screen, given) in configured {
        let mut s = StartPlace::new(false).remembered(None);
        let hidden = Seen { size: Some(given), ..Default::default() };
        assert!(s.step(&hidden, 0.0, 1.0).is_empty() && !s.done());
        for now in [0.3, 0.4, 0.4 + 2.0 * PLACE_AFTER_SECONDS] {
            let seen = Seen { screen: Some(screen), ..hidden };
            assert!(s.step(&seen, now, 1.0).is_empty(), "{given:?} on {screen:?} at {now}");
        }
        assert!(s.done());
    }
}

/// The wait for the system's answer runs from the show, not from eframe's first pass: a first paint of 0.3 s, or one
/// longer than the time a window that can't be placed by is waited for, then a pass that still sees the built size
/// decides nothing, and the next pass decides by the size it sees then, the system's (here 1366 × 712 below the panels
/// of a 1366 × 768 screen) or, still the built size, the fit (review of #6963).
#[test]
fn a_first_window_is_decided_a_while_after_it_shows() {
    use egui::ViewportCommand as C;
    let screen = [1366.0, 768.0];
    let built = Seen { size: Some(screen), screen: Some(screen), ..Default::default() };
    for paint in [0.3, PLACE_WITHIN_SECONDS + 0.1] {
        for (then, told) in [([1366.0, 712.0], vec![]), (screen, vec![C::InnerSize(egui::vec2(1350.0, 688.0))])] {
            let mut s = StartPlace::new(false).remembered(None);
            assert!(s.step(&built, 0.0, 1.0).is_empty() && !s.done());
            assert!(s.step(&built, paint, 1.0).is_empty() && !s.done(), "decided at the show, painted at {paint}");
            assert!(s.step(&built, paint + 0.08, 1.0).is_empty() && !s.done(), "decided before the wait, painted at {paint}");
            let seen = Seen { size: Some(then), ..built };
            assert_eq!(s.step(&seen, paint + 0.11, 1.0), told, "{then:?}, painted at {paint}");
            assert!(s.done());
        }
    }
}

/// The inner size a first launch on `screen` is fitted to when the system says its frame is `frame` and its outer top
/// left corner is `at` (desktop points; `None`: it doesn't say, as on Wayland), at interface zoom 1.
fn first_window_at(screen: [f32; 2], frame: [f32; 2], at: Option<[f32; 2]>) -> [f32; 2] {
    let built = [DEFAULT_SIZE[0].min(screen[0]), DEFAULT_SIZE[1].min(screen[1])];
    let outer = at.map(|at| egui::Rect::from_min_size(egui::pos2(at[0], at[1]), egui::vec2(built[0] + frame[0], built[1] + frame[1])));
    let seen = Seen { size: Some(built), screen: Some(screen), outer, ..Default::default() };
    let mut s = StartPlace::new(false).remembered(None);
    assert!(s.step(&seen, 0.0, 1.0).is_empty() && s.step(&seen, 0.3, 1.0).is_empty());
    let told = s.step(&seen, 0.3 + PLACE_AFTER_SECONDS, 1.0);
    assert!(s.done());
    told.iter().rev().find_map(|c| if let egui::ViewportCommand::InnerSize(v) = c { Some([v.x, v.y]) } else { None }).unwrap_or(built)
}

/// A first window the system put lower than the top of its screen is fitted from where it is, downwards only: on a
/// 1366 × 768 screen with a 48-point taskbar and a 32-point title bar, one whose outer top is 40 points down ends at
/// the taskbar, not 40 points into it. Across, and for one the system doesn't place (Wayland), one placed left of or
/// above the desktop's origin (negative), past the screen's width or more than 80 points down, the screen-only
/// estimate stands (review of #6963).
#[test]
fn a_first_window_is_fitted_from_where_it_is() {
    let screen = [1366.0_f32, 768.0];
    let (frame, taskbar) = ([16.0_f32, 32.0_f32], 48.0_f32);
    let usable_bottom = screen[1] - taskbar;
    let estimated = first_window_at(screen, frame, None);
    assert_eq!(estimated, first_window(screen, 1.0), "nothing said: as before");
    // (the frame measured, not taken for the estimate's: a taller title bar is counted too)
    for (at, frame) in [[0.0, 0.0], [40.0, 40.0], [8.0, 26.0]].into_iter().flat_map(|at| [(at, frame), (at, [2.0, 37.0])]) {
        let fit = first_window_at(screen, frame, Some(at));
        // its outer bottom at the taskbar (and not short of it by more than a rounding); across as estimated
        let bottom = at[1] + frame[1] + fit[1];
        assert!(bottom <= usable_bottom + SAME_WITHIN && bottom >= usable_bottom - SAME_WITHIN, "{at:?} {frame:?}: {fit:?} ends at {bottom}");
        assert_eq!(fit[0], estimated[0], "{at:?} {frame:?}: across is the estimate");
    }
    // left of the desktop's origin, past the screen's width, above the screen, or lower than 80 points: the estimate
    for at in [[-1300.0, 40.0], [1366.0, 40.0], [40.0, -700.0], [0.0, 81.0], [0.0, 150.0], [0.0, 400.0], [40.0, 768.0 + 40.0]] {
        assert_eq!(first_window_at(screen, frame, Some(at)), estimated, "{at:?}");
    }
    // a screen with room for the default keeps it when the window is placed high enough, and fits it when it isn't
    assert_eq!(first_window_at([1920.0, 1080.0], frame, Some([0.0, 0.0])), DEFAULT_SIZE);
    let lower = first_window_at([1920.0, 1080.0], frame, Some([20.0, 26.0]));
    assert!(same(lower, [DEFAULT_SIZE[0], 1080.0 - taskbar - frame[1] - 26.0]), "{lower:?}");
}

/// A first start on a second screen beside, above or below a 1920 × 1080 one at the desktop's origin (wider or
/// narrower, at 100, 150 and 200 %) never opens smaller than the screen-only estimate, except by what the place the
/// system gave it on a screen aligned with the first one's top really leaves down (review of #6963, w5).
#[test]
fn a_first_window_on_a_second_screen_is_not_misread() {
    let first = [1920.0_f32, 1080.0];
    let frame = [16.0_f32, 39.0];
    for pixels in [[2560.0_f32, 1440.0], [3840.0, 2160.0], [1366.0, 768.0]] {
        for scale in [1.0_f32, 1.5, 2.0] {
            let screen = [pixels[0] / scale, pixels[1] / scale];
            let estimated = first_window_at(screen, frame, None);
            // (a cascaded window's outer top left corner, in the second screen's points, as egui reports it)
            let right = [first[0] / scale + 17.0, 26.0];
            let left = [-screen[0] + 17.0, 26.0];
            for at in [right, left] {
                let fit = first_window_at(screen, frame, Some(at));
                let needs = screen[1] - at[1] - frame[1] - 48.0;
                assert_eq!(fit[0], estimated[0], "{screen:?} at {at:?}: narrower than estimated");
                assert!(
                    fit[1] + SAME_WITHIN >= estimated[1].min(needs).max(MIN_SIZE[1]).min(screen[1]),
                    "{screen:?} at {at:?}: {fit:?} < {estimated:?}"
                );
                assert!(fit[1] <= estimated[1] + SAME_WITHIN, "{screen:?} at {at:?}: {fit:?} > {estimated:?}");
            }
            let above = [17.0, -screen[1] + 26.0];
            let below = [17.0, first[1] / scale + 26.0];
            for at in [above, below] {
                assert_eq!(first_window_at(screen, frame, Some(at)), estimated, "{screen:?} at {at:?}");
            }
        }
    }
}

/// A first start on a 1920 × 1080 screen right of a 2560 × 1440 one and offset down from its top (centred, 100 or
/// 50 points lower) keeps 1600 × 1000, the estimate: its place is past its own width (review of #6963, w6). One
/// that still passes the rule, a 2560 × 1080 screen right of a 1920 × 1080 one whose top lies 50 points lower, opens
/// shorter than its room by at most that offset.
#[test]
fn a_first_window_on_an_offset_side_screen_keeps_the_estimate() {
    let frame = [16.0_f32, 39.0];
    let screen = [1920.0_f32, 1080.0];
    let estimated = first_window_at(screen, frame, None);
    for offset in [180.0_f32, 100.0, 50.0] {
        assert_eq!(first_window_at(screen, frame, Some([2577.0, offset + 26.0])), estimated, "offset {offset}");
    }
    let (wide, offset) = ([2560.0_f32, 1080.0], 50.0_f32);
    let room = wide[1] - 26.0 - frame[1] - 48.0;
    let fit = first_window_at(wide, frame, Some([1937.0, offset + 26.0]));
    assert!(fit[1] + SAME_WITHIN >= room - offset && fit[1] < room - SAME_WITHIN, "{fit:?} vs room {room}");
}

/// A slow first paint (the first usable pass after the show at 5.1 s) uses up none of the waits that follow it: a
/// window remembered maximized is still maximized, and one remembered larger than its screen still fitted. A window
/// that is usable once and then not (minimized) is waited for from that pass, not from the first, and given up on in
/// time (review of #6963).
#[test]
fn a_slow_first_paint_still_places_the_window() {
    use egui::ViewportCommand as C;
    let late = PLACE_WITHIN_SECONDS + 0.1;
    let mut s = StartPlace::new(true);
    assert!(s.step(&Seen::default(), 0.0, 1.0).is_empty(), "not shown yet");
    assert!(s.step(&window([1300.0, 800.0]), late, 1.0).is_empty() && !s.done(), "a frame first");
    assert_eq!(s.step(&window([1300.0, 800.0]), late + 0.2, 1.0), vec![C::Maximized(true)]);
    let full = Seen { zoomed: true, ..window([2560.0, 1392.0]) };
    assert!(s.step(&full, late + 1.0, 1.0).is_empty() && s.done());
    // remembered larger than its screen, first seen late: fitted
    let big = Seen { size: Some([3000.0, 2000.0]), screen: Some([1920.0, 1080.0]), ..Default::default() };
    let mut s = StartPlace::new(false).remembered(Some([3000.0, 2000.0]));
    assert!(s.step(&Seen::default(), 0.0, 1.0).is_empty());
    assert_eq!(s.step(&big, late, 1.0), vec![C::InnerSize(egui::vec2(1728.0, 972.0))]);
    // a first window seen once after the show, then minimized: waited for from that pass, and not for ever
    let screen = [1366.0, 768.0];
    let built = Seen { size: Some(screen), screen: Some(screen), ..Default::default() };
    let minimized = Seen { minimized: true, ..built };
    let mut s = StartPlace::new(false).remembered(None);
    assert!(s.step(&built, 0.0, 1.0).is_empty());
    assert!(s.step(&built, 4.0, 1.0).is_empty() && !s.done(), "decided at the show");
    assert!(s.step(&minimized, 4.0 + PLACE_WITHIN_SECONDS - 0.1, 1.0).is_empty() && !s.done(), "given up on early");
    assert!(s.step(&minimized, 4.0 + PLACE_WITHIN_SECONDS + 0.1, 1.0).is_empty() && s.done(), "waited for ever");
    assert_eq!(s.waits(), None);
    // one never usable after the show is given up on from its first pass, also when that pass was usable
    let mut s = StartPlace::new(false).remembered(None);
    assert!(s.step(&built, 0.0, 1.0).is_empty());
    assert!(s.step(&minimized, PLACE_WITHIN_SECONDS + 0.1, 1.0).is_empty() && s.done());
}

/// A first launch opens a window whose frame, with the desktop's bars, fits its screen, on every common screen and
/// interface zoom (issue #2472): the title bar and borders around the inner size, and a taskbar or top bar and panel,
/// are modelled here at the sizes the desktops document, not taken from the code. It is never larger than the default,
/// a larger screen never gives a smaller window, a 1920 × 1080 screen keeps the default, and the size it gets is
/// remembered and kept at the next launches.
#[test]
fn a_first_window_and_its_frame_fit_beside_the_desktop_bars() {
    // screens in system points, and the same pixels at a display scale of 1.25 and 1.5
    let pixels = [
        [1024.0_f32, 768.0],
        [1280.0, 720.0],
        [1280.0, 1024.0],
        [1366.0, 768.0],
        [1440.0, 900.0],
        [1600.0, 1000.0],
        [1680.0, 1050.0],
        [1707.0, 1067.0],
        [1638.0, 1024.0],
        [1920.0, 1080.0],
        [2048.0, 1000.0],
        [1600.0, 2560.0],
        [1000.0, 1600.0],
        [2560.0, 1600.0],
        [2560.0, 1440.0],
        [800.0, 500.0],
    ];
    let mut screens: Vec<[f32; 2]> = Vec::new();
    for scale in [1.0_f32, 1.25, 1.5] {
        screens.extend(pixels.iter().map(|p| [p[0] / scale, p[1] / scale]));
    }
    // (frame across, frame down, bars down): a title bar and borders with a 48 or 40 point taskbar, a top bar with a
    // panel along the bottom, a menu bar with the Dock hidden or at the side
    let desktops = [(2.0_f32, 32.0_f32, 48.0_f32), (2.0, 31.0, 40.0), (2.0, 37.0, 32.0), (0.0, 30.0, 44.0), (0.0, 28.0, 25.0)];
    for zoom in [1.0_f32, 1.5] {
        let min = [MIN_SIZE[0] * zoom, MIN_SIZE[1] * zoom];
        for &screen in &screens {
            let fit = first_window(screen, zoom);
            let at = format!("{fit:?} on {screen:?} at {zoom}");
            for i in 0..2 {
                // never larger than the default (nor the screen), never below the minimum unless the screen is smaller
                assert!(fit[i] <= DEFAULT_SIZE[i].max(min[i]).min(screen[i]) + 0.01, "{at}");
                assert!(fit[i] >= min[i].min(screen[i]) - 0.01, "{at}");
            }
            for (across, down, bars) in desktops {
                // the outer window and the bars fit the screen, unless the minimum is too large for that
                if min[0] + across <= screen[0] {
                    assert!(fit[0] + across <= screen[0] + 0.01, "{at} across {across}");
                }
                if min[1] + down + bars <= screen[1] {
                    assert!(fit[1] + down + bars <= screen[1] + 0.01, "{at} with {down} + {bars} down");
                }
            }
            // a larger screen never gives a smaller window
            for &other in &screens {
                if other[0] >= screen[0] && other[1] >= screen[1] {
                    let larger = first_window(other, zoom);
                    assert!(larger[0] >= fit[0] - 0.01 && larger[1] >= fit[1] - 0.01, "{larger:?} on {other:?} vs {at}");
                }
            }
            if fit[0] < screen[0] - 2.0 && fit[1] < screen[1] - 2.0 {
                launches_settle(screen, fit, zoom);
            }
        }
        // the default fits a 1920 × 1080 screen (and 1638 points across) as it is: nothing is sent
        for screen in [[1920.0, 1080.0], [2560.0, 1440.0], [1638.0, 1080.0]] {
            let seen = Seen { size: Some(DEFAULT_SIZE), screen: Some(screen), ..Default::default() };
            let mut s = StartPlace::new(false).remembered(None);
            assert!(s.step(&seen, 0.0, zoom).is_empty() && !s.done(), "{screen:?} at {zoom}");
            assert!(s.step(&seen, 0.1, zoom).is_empty() && !s.done(), "{screen:?} at {zoom}");
            assert!(s.step(&seen, 0.1 + PLACE_AFTER_SECONDS, zoom).is_empty() && s.done(), "{screen:?} at {zoom}");
        }
    }
    // a screen just taller than the default (1280 × 1024, 1680 × 1050) still leaves room for the bars down
    for screen in [[1280.0, 1024.0], [1680.0, 1050.0], [2560.0 / 1.5, 1600.0 / 1.5]] {
        let fit = first_window(screen, 1.0);
        assert!(fit[1] + 32.0 + 48.0 <= screen[1] + 0.01 && fit[1] < DEFAULT_SIZE[1], "{fit:?} on {screen:?}");
    }
    // opened maximized (the system fits it to the work area): left alone
    let maximized = Seen { zoomed: true, size: Some([1366.0, 728.0]), screen: Some([1366.0, 768.0]), ..Default::default() };
    let mut s = StartPlace::new(false).remembered(None);
    assert!(s.step(&maximized, 0.0, 1.0).is_empty());
    assert!(s.step(&maximized, 0.1, 1.0).is_empty());
    assert!(s.step(&maximized, 0.1 + PLACE_AFTER_SECONDS, 1.0).is_empty() && s.done());
    // and one the desktop maximizes as it shows it, after a first pass at the built size
    let mut s = StartPlace::new(false).remembered(None);
    assert!(s.step(&Seen { zoomed: false, size: Some([1366.0, 768.0]), ..maximized }, 0.0, 1.0).is_empty());
    assert!(s.step(&maximized, 0.1, 1.0).is_empty());
    assert!(s.step(&maximized, 0.1 + PLACE_AFTER_SECONDS, 1.0).is_empty() && s.done());
}

/// A size the person chose keeps its own rule on the same screens: it is fitted only when larger than the screen,
/// and one as large as the screen on a side, or on both, is theirs to keep (a review thread on #6963 asked that a
/// saved 1600 × 1000 stays on such a screen).
#[test]
fn a_saved_size_is_fitted_only_when_larger_than_its_screen() {
    use egui::ViewportCommand as C;
    let kept = [
        ([1600.0, 1000.0], [1600.0, 1000.0]),
        ([1600.0, 1000.0], [2048.0, 1000.0]),
        ([1600.0, 1000.0], [1600.0, 2560.0]),
        ([1600.0, 1000.0], [1920.0, 1080.0]),
        ([1366.0, 768.0], [1366.0, 768.0]),
    ];
    for (saved, screen) in kept {
        let seen = Seen { size: Some(saved), screen: Some(screen), ..Default::default() };
        let mut s = StartPlace::new(false).remembered(Some(saved));
        assert!(s.step(&seen, 0.0, 1.0).is_empty() && s.done(), "{saved:?} on {screen:?}");
    }
    // larger on one side: fitted on both, as before
    let seen = Seen { size: Some([1600.0, 864.0]), screen: Some([2048.0, 864.0]), ..Default::default() };
    let mut s = StartPlace::new(false).remembered(Some([1600.0, 1000.0]));
    let Some(C::InnerSize(asked)) = s.step(&seen, 0.0, 1.0).last().cloned() else { panic!("not fitted") };
    assert!(asked.x < 2048.0 && asked.y < 864.0, "{asked:?}");
}

/// The window fitted on a first launch (`fit`, on `screen`) is remembered once it has rested, and every later launch
/// opens at that size and leaves it as it is (issue #2472).
fn launches_settle(screen: [f32; 2], fit: [f32; 2], zoom: f32) {
    let fitted = Seen { size: Some(fit), screen: Some(screen), ..Default::default() };
    for live in [true, false] {
        let mut remembered = None;
        for launch in 0..3 {
            let mut watch = WindowWatch::told_live(live);
            for frame in 0..10 {
                remembered = watch.note(remembered, &fitted, 1.0 + f64::from(frame) * 0.1);
            }
            let kept = remembered.and_then(WindowPlace::checked);
            assert_eq!(kept, Some(place(fit, false)), "remembered on {screen:?}, launch {launch}");
            let mut next = StartPlace::new(false).remembered(kept.map(|w| w.size));
            assert!(next.step(&fitted, 0.0, zoom).is_empty() && next.done(), "refitted on {screen:?}, launch {launch}");
        }
    }
}

/// A window kept hidden while it is being placed still ends the placement in time, and then stops asking to be
/// looked at (CodeRabbit on #2974).
#[test]
fn placement_ends_in_time_while_the_window_is_hidden() {
    let mut s = StartPlace::new(true);
    s.idle(0.0);
    assert!(!s.done() && s.waits().is_some(), "still within its time");
    s.idle(PLACE_WITHIN_SECONDS + 0.1);
    assert!(s.done());
    assert_eq!(s.waits(), None);
    assert!(s.step(&window([1300.0, 800.0]), PLACE_WITHIN_SECONDS + 0.2, 1.0).is_empty());
}
