# python_behavior

In-range integer, recursion, loop and string behavior of the Python→Rust conversion.
`tests/behavior.rs` runs the original with Python and the generated Rust compiled with `rustc`
and compares stdout. Integer overflow is NOT covered: Python integers are unbounded, Rust `i64` is not.
