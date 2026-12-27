# mixed all to rust

Status: **PASS**

Sources: `typescript,javascript,python,go,java,rust,c,cpp`

Target: `rust`

Command (run from the Universal repo root on `main`):

```powershell
universal convert test/src --target rust --sources typescript,javascript,python,go,java,rust,c,cpp --output test/out/combined-to-rust --json
```

Input: `input/` (the whole mixed `test/src` tree; only the selected languages are converted, identified-only languages are excluded)

Generated output: `output/` (one bounded subproject per language group)
