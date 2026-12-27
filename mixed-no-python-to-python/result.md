# mixed no python to python

Status: **PASS**

Sources: `typescript,javascript,go,java,rust,c,cpp`

Target: `python`

Command (run from the Universal repo root on `main`):

```powershell
universal convert test/src --target python --sources typescript,javascript,go,java,rust,c,cpp --output test/out/combined-nopython-to-python --json
```

Input: `input/` (the whole mixed `test/src` tree; only the selected languages are converted, identified-only languages are excluded)

Generated output: `output/` (one bounded subproject per language group)
