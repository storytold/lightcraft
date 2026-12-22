# Lithuanian (Lietuvių) localization

Language code: `lt`  
Language name: Lietuvių  
Script: Latin

## Translation notes

- Use natural, concise Lithuanian UI wording rather than literal English word order.
- Preserve all formatting placeholders exactly; use the matching `*-formats.json` catalog for formatted messages.
- Keep menu labels and short controls concise. Use consistent terminology across dialogs, panels, and export settings.
- Prefer **„Panaikinti pažymėjimą“** for clearing a selection; avoid the non-standard UI wording „nužymėti“.
- Use **„Ilgoji kraštinė“** and **„Trumpoji kraštinė“** for export dimensions.
- Use **„Triukšmo slopinimas“**, **„Triukšmo slopinimo stiprumas“**, and **„Spalvinio triukšmo slopinimas“** for noise-reduction controls.
- Use **„Atspalvis“** for Tint and **„Atrankos kriterijai“** for Filter by.
- Use **„Originalios nuotraukos aplankas“** for Same folder as original photos.

## Validation

The Lithuanian catalog is registered in `crates/ui-egui/src/i18n.rs` and exposed through the language menu. Keep the catalog JSON valid and ensure every formatted translation preserves its source placeholders.
