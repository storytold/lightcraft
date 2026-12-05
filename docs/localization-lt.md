# Lietuvių

Lietuvių kalba (`lt`, endonym **Lietuvių**) is selected in **Settings → General → Language → Lietuvių**. The choice applies immediately and is saved with the user's preferences. The locale tags `lt`, `lt-LT`, `lt_LT.UTF-8` and `lt-Latn-LT` resolve to the same language.

## Terminology

Use consistent Lithuanian photography and interface terminology across menus, panels, dialogs, tooltips and format messages. The established choices include:

- Noise Reduction → **Triukšmo slopinimas**
- Noise Reduction Strength → **Triukšmo slopinimo stiprumas**
- Color Noise Reduction → **Spalvinio triukšmo slopinimas**
- Tint → **Atspalvis**
- Spot Color → **Baltos spalvos balanso pipetė**
- Filter by → **Atrankos kriterijai**
- Same folder as original photos → **Originalios nuotraukos aplankas**
- Basic → **Pagrindinis**
- Red Eye Removal → **Raudonų akių koregavimas**
- Print Size → **Spaudinio mastelis**

Keep product names, file formats, keyboard shortcuts, identifiers and user-entered values unchanged. Translate visible interface labels and explanatory text, not command IDs or file-format tokens.

## Formatting

- Use Lithuanian diacritics: ą, č, ę, ė, į, š, ų, ū, ž and their uppercase forms.
- Preserve every named and positional format placeholder and its format specifier. When Lithuanian word order differs, use the same Rust format arguments by name or position.
- Prefer natural Lithuanian word order that remains grammatical for all values; do not assume English singular/plural rules map directly to Lithuanian.
- Use the UI's established arrow separator **→** for menu paths.
- Use Lithuanian date order and a 24-hour clock.

## Verification

The locale is registered as `lt` with the Latin script. The language-switch test checks menu selection, persistence, system locale tags and Lithuanian glyphs. Run the catalog, placeholder, translation-gap and font checks described in [localization.md](localization.md). A missing catalog entry falls back to English; the translation-gap report is the source of truth for strings that still need translation.
