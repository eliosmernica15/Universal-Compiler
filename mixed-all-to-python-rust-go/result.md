# mixed all to python rust go

Status: **PASS**

Sources: `typescript,javascript,python,go,java,rust`

Targets: `python`, `rust`, `go` (one fan-out operation)

Command (run from the Universal repo root on `main`):

```powershell
universal convert test/src --target python --target rust --target go --sources typescript,javascript,python,go,java,rust --output test/out/combined-fanout-all --json
```

Input: `input/`

Generated output: `output/` (6 language groups per target)
