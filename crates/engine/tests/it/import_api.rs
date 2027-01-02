use lightcraft_engine::import::{FileFacts, ImportReport};

#[test]
fn import_structs_can_be_constructed_outside_the_engine() {
    let _facts = FileFacts { captured: None, ..Default::default() };
    let _report = ImportReport { scanned: 1, ..Default::default() };
}
