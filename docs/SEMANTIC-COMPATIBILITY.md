# Semantic Compatibility

A program that compiles is not necessarily equivalent. This table records what
UNIVERSAL actually knows about each conversion pair. It is deliberately
conservative: a case is marked `P` only when a behavior-based test demonstrates
it, and unproven cases are not promoted.

Legend:

- **P** - preserved for the tested subset, with a behavior test (executed
  Python, compiled/run Rust, or equivalent assertions).
- **R** - converts with a documented restriction that can change behavior.
  Review before production use.
- **X** - explicitly rejected: conversion fails with a diagnostic and publishes
  no output.
- **N** - not implemented: the construct is not represented or has no target
  support.

Columns: `TS-Py` TypeScript module to Python dataclasses, `TS-Rs` TypeScript
module to Rust module, `Py-Rs` Python module to Rust module. DTO slices are
covered separately at the end.

## Language constructs

| Construct | TS-Py | TS-Rs | Py-Rs | Restriction / evidence |
|---|---|---|---|---|
| Primitive fields and parameters | P | P | P | Generated Python is executed and generated Rust is compiled by the workspace tests. |
| Interfaces / structs | P | P | P | Simple field records. |
| Optional and nullable fields | P | P | P | Both `null` and `undefined` collapse to `Option`/`None`; the distinction is lost (`R` for TS sources). |
| Arrays as fields and parameters | P | P | R | Rust `Vec<T>`; Python `list[T]`. Python `list[T]` *annotations* are rejected by the frontend (`X`), list literals work. |
| Map and set type references | R | R | N | IR supports `Map`/`Set`; Rust uses `HashMap`/`HashSet`, which do not preserve insertion order. Iteration-order-sensitive code must be reviewed. |
| Union types | P | X | X | Python target emits `A | B`; Rust backend refuses unions. |
| Generic type arguments | R | R | N | Type references are preserved. Unconstrained generic *function* declarations (`function f<T>`) are lowered (IR `type_parameters`, Rust `<T>`, Python `TypeVar`) and tested against Node; constraints, defaults, generic classes/methods are refused. |
| Enums | P | P | P | Unit variants. |
| Type aliases | P | P | P | |
| Typed functions | P | P | P | Parameter, return and local types are required. |
| Classes, constructors, methods | P | R | P | Rust lowers to a struct plus `impl`; Methods that assign fields are emitted with `&mut self` (behavior-tested for Python counters); callers need a mutable binding. |
| Generic classes (`class Box<T>`) | P | P | X | Unconstrained class type parameters only (IR `type_parameters` on classes, scoped to the class). Python `Generic[T]`; Rust `struct Box<T>` + `impl<T: Clone>`. Behavior-tested with number and string instantiations. Refused: constraints/defaults, generic methods, generic class + `implements` on Rust. `new Box<T>(..)` type arguments are inferred from the declared type, not read. |
| Python `Protocol` as a source | n/a | n/a | P | `class Shape(Protocol)` with stub methods lowers to an IR interface (Rust `trait`); a class that explicitly lists the Protocol as a base becomes `implements`. Behavior-tested against real Python (`behavior.rs`). Structural conformance without an explicit base is NOT inferred. Refused: data members, async methods, non-stub bodies, `ABC`. |
| Python generics as a source | n/a | n/a | P | `T = TypeVar("T")` with generic functions and `class Box(Generic[T])`; `Box[int]` annotations; behavior-tested against real Python (`behavior.rs`). Bounds, constraints, variance and cross-module TypeVars are refused. |
| Generic constraints (`T extends Shape`, `TypeVar(bound=Shape)`) | P | P | P | Bound must be an interface/Protocol in the same compilation. IR `bounds` on type parameters (validated); Rust `T: Shape`, Python `TypeVar("T", bound="Shape")`. Behavior-tested in TS (Node) and Python. Refused: primitive/class bounds, several bounds on Python, defaults, variance. |
| Interfaces (method signatures) | P | P | X | TS `interface` with only method signatures is a first-class IR `interface` declaration: Python `Protocol`, Rust `trait` (+ `impl Trait for Type`; parameters become `impl Trait`). Behavior-tested against Node (`ts_behavior.rs`). Rust refuses interface-typed fields/locals/returns, implementing methods that mutate fields, generics and mixed data+method interfaces. Interface `extends` is supported. |
| Inheritance | P | X | X | Python target preserves base ordering; Rust refuses inheritance. |
| Exceptions (`try`/`catch`/`throw`) | P | X | X | Rust has no exception semantics. |
| `async`/`await` | P | X | X | TS `async f(): Promise<T>` lowers to an async function returning `T`; behavior-tested against Node via Python `asyncio` (`tests/ts_async.rs`). Rust has no generated async runtime and refuses. Python async is not yet supported as a source. |
| `while`, `for`, `for ... of` | P | P | P | Loop bindings are scoped. |
| `switch` without fallthrough | P | P | P | Lowered to `if`/`elif` or `if`/`else` chains. |
| `switch` with fallthrough | X | X | X | Refused. |
| `break` / `continue` | P | P | P | |

## Expression semantics

| Construct | TS-Py | TS-Rs | Py-Rs | Restriction / evidence |
|---|---|---|---|---|
| Non-boolean truthiness in conditions | R | X | R | The Rust backend accepts only syntactically boolean conditions (comparisons, booleans, `!`, and identifiers/locals declared boolean); numeric or collection conditions are refused. Array/collection truthiness is also refused by the TypeScript frontend. Python truthiness (empty list is false) differs from JavaScript (empty array is true) in the Python target. |
| `&&` / `\|\|` / `and` / `or` returning operands | R | X | X | Rust `&&`/`||` are boolean-only. The Rust backend now refuses them instead of emitting uncompilable code. Python `and`/`or` return operands but use Python truthiness. |
| Division `/` | P | R | R | Rust emits `f64` division, matching Python/JavaScript float results for small numbers. Precision above 2^53 and division by zero differ (`ZeroDivisionError` vs infinity); a literal zero divisor is refused (`X`). |
| Floor division `//` and `%` | N | N | N | Not represented in the IR; refused. |
| Integer width and overflow | R | R | R | Python integers are arbitrary precision; Rust uses fixed-width integers. Generated `+`, `-`, `*` go through a per-module checked adapter that panics with `integer overflow` instead of wrapping (tested in `tests/behavior.rs`); the result differs from Python only in that it fails where Python would produce a bigint. Integer literals that cannot fit `i64` are refused (`X`). |
| Indexing `value[index]` | P | X | X | Rust refused: JS/Python numeric indices are not `usize` and `String` indexing has no faithful equivalent. Element types are not tracked. |
| String indexing and slicing | R | X | N | Python target string indexing works; Rust refuses. Slicing is not represented. |
| Collection/object aliasing and mutation | R | X | X | Python/JavaScript assignment aliases heap values. Rust moves non-`Copy` values, so binding from an identifier with a non-`Copy` type is refused; index assignment is refused. |
| `None`/`null`/`undefined` equality | P | P | P | `x == None` lowers to `is_none()`/`is_some()`; optional returns of `None` and literals lower to `None`/`Some(..)`. Returning an identifier from an optional function is refused because it may already be an `Option`. JS `null` versus `undefined` identity is not preserved. |
| Identity (`is`, `===` on objects) | N | N | N | Not represented. |
| Membership (`in`) | N | N | N | Not represented. |
| Default arguments | X | X | X | Python frontend rejects defaults. |
| Unknown built-ins | X | X | X | Only documented built-ins convert. |
| JS `NaN` / infinities | R | R | R | IEEE-754 floats are preserved, but JavaScript number semantics are not fully modeled. |
| Loose versus strict equality | N | N | N | Only the represented equality operator converts. |
| Sparse arrays | N | N | N | Not modeled. |
| Object key ordering | R | R | R | Rust maps are unordered; Python dictionaries and JS objects preserve insertion order. |
| Evaluation order and side effects | R | R | R | Left-to-right is assumed, not proved for every expression. |
| Promise / asynchronous return | N | X | X | Rust async is refused; Promise semantics are not modeled. |
| `undefined` return values | R | R | R | Mapped to `None` / `()`; no JS `undefined` identity. |

## DTO slices (TypeScript interfaces)

| Construct | Pydantic | Rust DTO | Notes |
|---|---|---|---|
| Primitive properties | P | P | string, number, boolean. |
| Primitive arrays | P | P | |
| Optional / union-null properties | P | P | `Option<T>` in Rust. |
| Same-file and unique relative-import references | P | P | Unresolved, ambiguous or package imports block (`X`). |
| Other union types | X | X | |
| By-value recursive Rust types | - | X | Array-indirected recursion is supported. |

## Known open audit work

- Operand-returning logical expressions for the Python target with JavaScript
  truthiness edge cases.
- Object/array aliasing in the Python target.
- Map iteration ordering.
- Python arbitrary-precision arithmetic and Rust runtime overflow behavior.
- Full property-based semantic comparison between source and generated code.

Every newly discovered semantic bug should become a minimized regression
fixture and either be fixed or explicitly refused. The Rust-lowering probes in
this audit found and closed: indexing, operand-returning logical operators,
literal zero divisors, non-`Copy` aliasing bindings, numeric conditions,
out-of-range integer literals, and `Option` equality/return handling. Each is
covered by a regression test in `universal-application`.

## Go target (TypeScript → Go, Python → Go)

Spec: `language = "go"`, `framework = "module"`, `platform = "library"`. Output is one flat `package backend` plus `go.mod` and a
small generated runtime (`uni_runtime.go`). Behavior-tested against Node (TypeScript fixture, 35 calls) and real Python (15 calls)
with the real Go toolchain (`ts_behavior.rs`, `go_backend.rs`).

| Construct | Go mapping / restriction |
|---|---|
| Functions, locals, `if`, `while`, `for ... of`/`in` | Direct. Every local is followed by `_ = x` so Go's unused-variable rule cannot reject valid source. |
| Arithmetic | `+ - *` use generic helpers: `int64` overflow panics (Python ints are unbounded), floats and strings behave natively. `/` is float division; a literal zero divisor is refused. |
| Conditions | Must be provably boolean; truthiness (`if n:`) is refused because Go has none. `and`/`or` refused (operand-returning in the source languages). |
| Classes | `struct` + `NewX` constructor + pointer-receiver methods; generic classes use Go generics. Inheritance, abstract classes, optional fields refused. |
| Interfaces / Protocols | Go `interface` (structural, so no `implements` emission); interface `extends` embeds. |
| Generics and bounds | Go type parameters; an interface bound becomes the constraint. |
| Enums | `type E int64` with `iota` constants named `E_Variant`; variants with data refused. |
| `switch` | `switch`/`case`; empty cases group into `case a, b:`. Each non-empty case must end in `break`/`return`/`continue` (fall-through is refused because Go has none). |
| Exceptions | `throw` -> `panic(uniThrown{...})`; `try/catch/finally` -> `uniTry` closures with `recover`, so function signatures are unchanged. Only source-level throws are catchable (runtime panics such as integer overflow still propagate). `return`/`break`/`continue` inside a closure-wrapped body are refused. Catch bindings are `any`. Verified against Node (`go_backend.rs`). The Python and Rust targets support them too (see below). |
| Refused | async, `for` with update, optional/map/set/union/tuple types, index expressions, lambdas, object literals, nested source paths (one flat package; declaration names must be unique across modules). |

## Method calls through member chains (TypeScript source)

`this.item.area()`, `p.left.area()` and deeper `a.b.c()` chains are accepted when every link resolves statically: the root is a typed
variable/parameter or `this`, and each field is found in a pre-scanned class-field table (declared fields and constructor parameter
properties). The final receiver must be a user class/interface/bounded type parameter. Unknown fields and primitive-typed receivers are
refused. This makes bounded generic classes (`class Holder<T extends Shape>`) usable end to end; verified Node = Python = Rust = Go
(`ts_behavior.rs`: `pair_total`, `holder_twice`). Python sources get the same treatment (annotated fields and `self.x = x` constructor folds feed the table; verified vs real Python in Rust and Go via `pair_total`). Not covered: chains through optional/union fields, call results
as receivers (`f().m()`), `new Holder<Square>(...)` explicit type arguments.

Call-result receivers: `make_square(s).area()` (TypeScript and Python) resolve through a pre-pass table of non-async, non-generic top-level function
return types; a function returning a primitive or an unknown type is refused as a receiver. Verified Node/Python = Rust = Go (`via_factory`).

Python target exceptions: `throw v` raises `_UniversalThrown(v)` (defined at the end of each module that throws) because Python cannot raise arbitrary
values; `catch` handles only source-level throws (duck-typed on `universal_value`, so cross-module throws work) and re-raises everything else; the catch binding is
the thrown value. Verified against Node alongside Go (`go_backend.rs::go_try_catch_finally_matches_node`).

## JavaScript (JSDoc-typed) source

`.js`/`.mjs` files are accepted only when their types are written as JSDoc: `@param {T} name`, `@returns {T}` on functions and methods, `/** @type {T} */`
before `let`/`const`/`var`, and constructors of the form `constructor(a, b) { this.a = a; this.b = b; }` with `@param` types (rewritten to parameter
properties; bare field declarations that the constructor re-declares are dropped). The text is normalized to TypeScript and goes through the normal
lowering, so every TypeScript refusal applies: missing `@param`/`@returns`/`@type` is refused, never guessed. Verified against Node executing the original
`.js` (`js_frontend.rs`: Python, Rust and Go agree). Limits: spans in the IR refer to the normalized text, not the `.js` bytes; imports resolve `./x`, `./x.js`,
`./x.mjs`; `export const f = (a, b) => ...` / `x => ...` (non-async, single-declarator `const`) is rewritten to a function declaration so the JSDoc above it applies (verified vs Node); no optional/nullable JSDoc types or `@typedef`.

## Go source language

Go is parsed with Tree-sitter Go (no toolchain is invoked) and lowered to the same IR, so
Go converts to Python, Rust and Go. Accepted: one package; package-level functions, typed
`const`, struct types and **pointer-receiver** methods; `int`/`int64`, `float64`, `string`,
`bool`, `[]T`, `*Struct`; `var`, `:=` (types inferred statically, never guessed), `=`, `op=`,
`++`/`--`, tuple assignment (right-hand sides evaluated first), `if`/`else`, `for` (condition,
three-clause, `range` over a slice as `_, v := range xs`), tag `switch` on int/string (cases
never fall through; `case 1, 2:` groups), arithmetic, comparisons, `&&`/`||`/`!`, calls,
field access, indexing, `&T{field: v}` literals and same-type `int64(x)`/`float64(x)`.

Refused with file:line:column (nothing is published): imports, goroutines/`defer`/`select`,
multiple results, maps, interfaces, generics, integer `/` (Go truncates), mixed-type
operands, value-typed structs and value receivers (Go copies; IR classes are references),
`continue` inside a three-clause `for` (the update clause would be skipped), `fallthrough`,
labels, package-level `var`, untyped constants. Go integers wrap on overflow while the
backends fail loudly; programs that stay in range behave identically. Verified against the
real Go toolchain in `apps/universal-cli/tests/go_frontend.rs`. The Python, Rust and Go
backends now also accept `and`/`or` when both operands are provably boolean, and grouped
empty `switch` cases (Python and Rust).

## Nullable values (TypeScript `T | null`)

`null` lowers to the IR unit literal and `T | null` to an optional type. Python emits
`x is None` / `x is not None`; Rust uses `Option<T>` with `.is_none()`/`.is_some()`. A read of an
optional outside a null comparison is emitted as `.clone().unwrap()` (the source is assumed to
have narrowed it with a guard such as `if (x === null) return ...;`), so a `None` there panics
rather than computing with `null`. Assigning to an optional variable and returning a non-literal
optional are refused in Rust. Go maps optional primitive parameters (`int`, `float`, `string`, `bool`) to `*T`: `x === null` becomes `x == nil` and a guarded read becomes `(*x)` (nil dereference panics). Optional locals, fields and non-primitive optionals are still refused or fail to compile in Go. Python source accepts `x is None` / `x is not None` (the only identity test supported) with the same lowering. Verified against Node and real Python in
`apps/universal-cli/tests/ts_nullable.rs`.

JSDoc nullable types `{number|null}` and `{?number}` (rewritten to `number | null`) take the same path, verified against Node in `ts_nullable.rs`. JSDoc `@typedef` and optional `[param]` syntax remain unsupported.

## Array length

New IR expression `Length { value, float }` (IR JSON kind `length`). Frontends: TypeScript `xs.length`, Python `len(xs)`,
Go `len(xs)`, each only on values statically typed as arrays (`T[]`, `list[T]`, `[]T`); strings, dicts and maps are
refused because their length differs per language/encoding. `float` is true for TypeScript (`number`). Backends: Python
`len(x)` (`float(len(x))`), Rust `(x.len() as i64|f64)`, Go `int64|float64(len(x))`. Verified against Node, Python and
Go in `apps/universal-cli/tests/length.rs`. 
Indexing reads (`xs[i]`): Rust `xs[usize::try_from(i as i64).expect(..)].clone()` and Go `xs[int64(i)]`; a negative
or out-of-range index panics in Rust/Go (Python raises `IndexError`; Python negative indices wrap and JavaScript yields
`undefined`, which the targets do not reproduce, so literal negative indices are refused). String indexing is refused in
Rust and fails to compile in Go (byte vs string). Assignment through an index is refused in Rust (`Vec` parameters are
owned, so the caller would not see the mutation). The Go backend emits it; slices alias like Python lists, verified against Python in `length.rs`.

## Loops, compound assignment, reserved words

TypeScript `for (init; cond; update)` lowers to `{ init; while (cond) { body; update } }`; `x++`, `x--`, `x += e`, `x -= e`,
`x *= e` lower to plain assignments (as statements and as the `for` update clause). A `continue` inside a three-clause
`for` is refused (the targets would skip the update). TypeScript numbers are floats, so the implicit `1` of `++` is a
float literal. Identifiers that are reserved in a target are renamed consistently by an IR pass before generation
(`universal_core::rename_identifiers`): Python appends `_` (`pass` -> `pass_`), Rust uses raw identifiers (`loop` ->
`r#loop`; `self`/`Self`/`super`/`crate`/`_` get `_`). The Go backend already had its own reserved-word table.
Found when a TypeScript function named `loop` produced uncompilable Rust. Verified against Node in `length.rs`.

## Frontend fixes in this round

- Comments inside blocks and class bodies no longer cause "unsupported ... `comment`" refusals (TypeScript and Python).
- A function with no return annotation that returns a value is refused (it used to be silently typed as unit).

Rust target exceptions: `throw` -> `std::panic::resume_unwind(Box::new("universal-throw"))` (skips the panic hook, so caught throws print nothing); `try` ->
`catch_unwind(AssertUnwindSafe(|| ...))` recognizing only that marker payload (a `&'static str`, so it works across generated modules), re-raising anything else;
`finally` runs on every path before any unwind continues. Function signatures are unchanged. Refused: `return`/`break`/`continue` that would leave the closure,
and a catch body that reads its binding (the thrown value is not carried). Verified against Node together with Go and Python (`go_backend.rs`).
