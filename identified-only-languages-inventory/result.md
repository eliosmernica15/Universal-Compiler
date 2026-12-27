# identified only languages inventory

Status: **IDENTIFIED ONLY**

Languages: `csharp`, `kotlin`, `swift`

These languages are recognized by extension and inventoried, but have no semantic frontend, so they are never converted. Conversion selections exclude them; the full mixed-tree inventory is in `output/inventory.json` (the identified-only files show `frontend_status: IDENTIFIED` and `translatable: false`). C and C++ are no longer in this list: both have semantic frontends (`c-to-*` and `cpp-to-*` scenarios).
