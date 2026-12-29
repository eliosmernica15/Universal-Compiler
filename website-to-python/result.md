# website to python

Status: **REFUSED (expected)**

Source: static website (`index.html`, `styles.css`, untyped DOM `app.js`)

Target: `python`

Command (run from the Universal repo root on `main`):

```powershell
universal convert test/website --target python --output test/out/website-to-python --json
```

Expected behavior: HTML/CSS are identified-only and the untyped DOM JavaScript produces no declarations, so conversion refuses and publishes nothing. Explicitly selecting `--sources javascript` is likewise refused with `frontend produced no declarations from the selected sources`.

Recorded diagnostic:

```text
error: unsupported construct: the source selection resolved to no convertible files
```

Input: `input/`

Generated output: none (refusal publishes nothing)
