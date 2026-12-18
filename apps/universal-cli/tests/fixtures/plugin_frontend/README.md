# Frontend plugin fixture project

Input for the process-isolated fixture frontend (`language_frontend`,
`frontend.parse`). The fixture returns a real semantic IR (a `FixtureModel`
struct) that the Rust module backend consumes. `input.fixture` is not a real
language; it exists to prove that plugin-provided IR flows through host
validation into normal backend generation.
