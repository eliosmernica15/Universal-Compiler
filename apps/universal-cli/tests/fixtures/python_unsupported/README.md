# Unsupported Python fixture

`dynamic.py` uses an untyped parameter and dynamic arithmetic. The documented
Python semantic frontend must refuse it with a source-located diagnostic and
publish no output.

Expected behavior: conversion fails; no destination directory exists.
