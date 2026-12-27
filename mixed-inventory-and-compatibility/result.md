# mixed inventory and compatibility

Status: **PASS**

Sources: `typescript,javascript,python,go,java,rust` (plus identified-only C, C++, C#, Kotlin, Swift in the same tree)

Targets checked: `python`, `rust`, `go`

Commands (run from the Universal repo root on `main`):

```powershell
universal inventory test/src --json
universal compatibility --inventory test/src --sources typescript,javascript,python,go,java,rust --targets python,rust,go --json
```

Result: 18 matrix cells, all `PARTIAL` (tested pairs), 0 blocked.

Input: `input/`

Evidence: `output/inventory.json`, `output/compatibility.json`
