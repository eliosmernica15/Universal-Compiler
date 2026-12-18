# Python module acceptance fixture

Small, original Python package used by the independent MCP Python-to-Rust
acceptance workflow (`tests/mcp_client.rs`).

`models.py` exercises the documented Python semantic subset: a class with a
typed constructor and method, plus a typed function with a branch. The MCP
client analyzes this project, plans a Rust module conversion, runs it as an MCP
task with progress, retrieves the report, and compiles the generated Rust with
the local toolchain.

Expected behavior: conversion succeeds and the generated Rust compiles.
