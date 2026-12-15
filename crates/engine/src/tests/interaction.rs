use serde_json::json;

use crate::{EngineError, Session};

#[test]
fn writes_and_end_naming_a_replaced_interaction_are_rejected_and_leave_the_new_one_intact() {
    let mut s = Session::with_demo();
    let id = s.active().expect("active demo photo");

    // Client 1 begins a crop/develop interaction and gets its serial.
    let first = s.execute("develop.beginInteraction", &json!({"label": "Crop"})).unwrap();
    let serial1 = first["interaction"].as_u64().expect("first interaction serial");
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5, "interaction": serial1})).unwrap();

    // Client 2 replaces it with its own interaction and applies a live edit.
    let second = s.execute("develop.beginInteraction", &json!({"label": "Contrast"})).unwrap();
    let serial2 = second["interaction"].as_u64().expect("second interaction serial");
    assert_ne!(serial1, serial2);
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 25.0, "interaction": serial2})).unwrap();

    let crop_before = s.develop_of(id).unwrap().crop.geometry;
    let undo_before = s.undo.len();

    // Client 1's stale develop.set, crop.drag, develop.endInteraction, and develop.cancelInteraction are rejected.
    let err = s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0, "interaction": serial1})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { ref cmd, ref msg } if cmd == "develop.set" && msg.contains("replaced")), "{err}");

    let err = s.execute("crop.drag", &json!({"handle": "bottomRight", "from": [1.0, 1.0], "to": [0.6, 0.6], "interaction": serial1})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { ref cmd, ref msg } if cmd == "crop.drag" && msg.contains("replaced")), "{err}");

    let err = s.execute("develop.endInteraction", &json!({"interaction": serial1})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { ref cmd, ref msg } if cmd == "develop.endInteraction" && msg.contains("replaced")), "{err}");

    let err = s.execute("develop.cancelInteraction", &json!({"interaction": serial1})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { ref cmd, ref msg } if cmd == "develop.cancelInteraction" && msg.contains("replaced")), "{err}");

    // Client 2's interaction is still live and untouched.
    assert_eq!(s.interaction_serial(), Some(serial2));
    assert_eq!(s.undo.len(), undo_before);
    let d = s.develop_of(id).unwrap();
    assert_eq!(d.light.exposure, 0.5);
    assert_eq!(d.light.contrast, 25.0);
    assert_eq!(d.crop.geometry, crop_before);

    // Client 2 ends its own interaction cleanly as one undo step.
    s.execute("develop.endInteraction", &json!({"interaction": serial2})).unwrap();
    assert_eq!(s.interaction_serial(), None);
    assert_eq!(s.undo.len(), undo_before + 1);
    assert_eq!(s.develop_of(id).unwrap().light.contrast, 25.0);

    // Once ended, naming serial2 is rejected too.
    let err = s.execute("develop.set", &json!({"control": "light.contrast", "value": 10.0, "interaction": serial2})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { ref cmd, ref msg } if cmd == "develop.set" && msg.contains("ended")), "{err}");
    assert_eq!(s.develop_of(id).unwrap().light.contrast, 25.0);

    // Omitting `interaction` keeps the existing unscoped behaviour.
    s.execute("develop.beginInteraction", &json!({"label": "Legacy"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert_eq!(s.interaction_serial(), None);
    assert_eq!(s.develop_of(id).unwrap().light.exposure, 1.0);
}

#[test]
fn a_serial_never_issued_is_unknown_not_replaced_or_ended() {
    let mut s = Session::with_demo();
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Crop"})).unwrap()["interaction"].as_u64().expect("serial");
    for bad in [0, serial + 100] {
        let err = s.execute("develop.set", &json!({"control": "light.contrast", "value": 10.0, "interaction": bad})).unwrap_err();
        assert!(matches!(err, EngineError::BadParams { ref msg, .. } if msg.contains("unknown interaction")), "{err}");
    }
    assert_eq!(s.interaction_serial(), Some(serial));
    s.execute("develop.endInteraction", &json!({"interaction": serial})).unwrap();
    let err = s.execute("develop.set", &json!({"control": "light.contrast", "value": 10.0, "interaction": serial + 100})).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { ref msg, .. } if msg.contains("unknown interaction")), "{err}");
}

#[test]
fn engine_commands_list_the_interaction_param_for_every_command_but_the_one_that_begins_it() {
    let s = Session::with_demo();
    for c in s.commands() {
        assert_eq!(c.params.contains("interaction?"), c.id != "develop.beginInteraction", "{}: {}", c.id, c.params);
    }
}

#[test]
fn a_command_that_refuses_unknown_params_takes_the_interaction_serial_and_the_journal_omits_it() {
    let mut s = Session::with_demo();
    let serial = s.execute("develop.beginInteraction", &json!({"label": "Crop"})).unwrap()["interaction"].as_u64().expect("serial");
    s.execute("print.set", &json!({"interaction": serial})).unwrap();
    assert!(s.journal.iter().all(|(_, p)| p.get("interaction").is_none()));
}
