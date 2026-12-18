# Unsupported TypeScript semantics fixture

Original fixture authored for UNIVERSAL. `src/models.ts` uses array truthiness
as a condition, a construct the Python and Rust backends cannot preserve.

`specs/python.toml` selects the Python dataclasses target.

Expected behavior: conversion fails with a structured diagnostic mentioning
truthiness, and no output directory is published.
