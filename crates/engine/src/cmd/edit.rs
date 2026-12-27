use serde_json::json;

use super::{CommandSpec, can_redo, can_undo, cmd};
use crate::REDO_WITHOUT_TRASH;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!("edit.undo", "Undo", ["Edit"], Some("Cmd+Z"), "{}", can_undo, |s, _| {
            s.refuse_while_trashing("edit.undo")?;
            s.end_interaction()?;
            Ok(json!({"undone": s.undo_step()?}))
        }),
        cmd!("edit.redo", "Redo", ["Edit"], Some("Cmd+Shift+Z"), "{}", can_redo, |s, p| {
            let redone = if p.get(REDO_WITHOUT_TRASH).is_some_and(|v| v == true) { s.redo_step_without_trash()? } else { s.redo_step()? };
            Ok(json!({"redone": redone}))
        }),
    ]
}
