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
covered separately at the end, and the Go target (from any supported source)
has its own section below.

The behavioral harness lives in `apps/universal-cli/tests/fixtures/behavior_harness/mod.rs`
and is included by `behavior.rs`, `ts_behavior.rs` and `ts_nullable.rs`: it converts
through the real CLI, runs the original program with its official runtime only as a
test oracle, compiles/runs the generated target with the real toolchain, compares
output lines, and proves refusals publish nothing. Every `P` below is backed by such
a test.

## Language constructs

| Construct | TS-Py | TS-Rs | Py-Rs | Restriction / evidence |
|---|---|---|---|---|
| Primitive fields and parameters | P | P | P | Generated Python is executed and generated Rust is compiled by the workspace tests. |
| Interfaces / structs | P | P | P | Simple field records. |
| Optional and nullable fields | P | P | P | `null` maps to `Option`/`None`; `undefined` is a distinct JavaScript value with no IR representation and is refused. |
| Arrays as fields and parameters | P | P | R | Rust `Vec<T>`; Python `list[T]`. Python `list[T]` annotations and literals convert; iteration, length and positive index reads are supported, while `append`, slicing and negative indices are refused. |
| Map and set type references | P | R | R | IR supports `Map`/`Set`, and the TypeScript frontend now lowers `Map<K, V>`/`Set<T>` annotations to them (previously unresolved). Rust uses `HashMap`/`HashSet`, which do not preserve insertion order, so iterating a dict/set is refused there. Rust maps only `Eq + Hash` primitive keys/elements (`string`, `int`, `bool`); `Map<number, ..>`/`Set<number>` are refused because `f64` cannot compile in a hash collection. A dict element read lowers to `HashMap::get(&key).cloned().expect(..)` (behavior-tested in `behavior.rs`, including a missing key failing instead of defaulting). Map/set literals and non-empty `Map`/`Set` expressions are refused by the Rust and Go targets; the Python target renders them in source order (see the Map and set expressions row). Python dict parameters/reads convert; Python dict literals and set literals are refused on the Rust path. |
| Map/Set member operations | P | R | X | `m.size`/`s.size` lowers to the existing `length` node (Python `len`, Rust `.len()`, Go `len`); `m.has(k)`/`s.has(v)` lowers to the IR `contains` node (Python `k in m`, Rust `contains_key`/`contains`, Go refuses because map/set types are not represented). Behavior-tested against Node in `ts_behavior.rs`; Rust compiles and runs the same functions. Empty `new Map()`/`new Set()` lowers to empty map/set expressions (Python `{}`/`set()`, Rust `HashMap::new()`/`HashSet::new()`; an empty collection has no order to lose). `m.get(k)` on maps lowers to the IR `map_get` node (Python `dict.get`, Rust `HashMap::get(&k).cloned()` yielding `Option`; a missing key is absent/`None`, so the result type is optional `T \| undefined`; Python `dict.get(key)` lowers the same way, without a default argument). `map.set(k, v)` as a statement lowers to an index assignment (Python `m[k] = v`; Rust renders `insert` only for locally created maps — parameter maps are by-value in Rust, so mutating them would not reach the caller and stays refused, as does `Vec` index assignment; Python `d[k] = v` follows the same local/parameter split). `set.add(v)` as a statement lowers to the IR `set_insert` node (Python `s.add(v)`; Rust `insert` for locally created sets only). `map.delete(k)`/`set.delete(v)` on identifier receivers lowers to the IR `collection_delete` node with its boolean result (Python renders membership-tested `discard`/`pop(..., None)`; Rust renders `remove` for locally created collections only, with the same parameter restriction as insertion). Statement-position `map.clear()`/`set.clear()` and Python `d.clear()`/`s.clear()` lower to the IR `collection_clear` node (Python `.clear()`; Rust `.clear()` with the same local-only rule). Refused with a diagnostic: `get` on sets, `keys`/`values`/`entries`/`forEach` and direct `for..of` iteration (Map yields entry pairs and Set order is insertion order, which no target preserves), and indexing (`m[k]` yields `undefined` in JavaScript but raises or panics in the targets). |
| Union types | P | X | X | Python target emits `A \| B`; Rust backend refuses unions. |
| Generic type arguments | R | R | R | Type references are preserved. Unconstrained generic *function* declarations (`function f<T>`) are lowered (IR `type_parameters`, Rust `<T>`, Python `TypeVar`) and tested against Node; constraints, defaults, generic classes/methods are refused. Python generics (`TypeVar`, `Generic[T]`, `Box[int]`) are supported as a source for the tested subset (see the Python generics row); variance, multiple bounds and cross-module TypeVars are refused. |
| Enums | P | P | P | Unit variants. |
| Type aliases | P | P | X | TypeScript aliases convert. A Python module-level alias assignment is refused as an untyped module constant (no alias form is supported). |
| Typed functions | P | P | P | Parameter, return and local types are required. |
| Classes, constructors, methods | P | R | P | Rust lowers to a struct plus `impl`; Methods that assign fields are emitted with `&mut self` (behavior-tested for Python counters); callers need a mutable binding. Python inheritance is preserved when the subclass declares no explicit constructor; a subclass constructor calling `super(...)` is refused. Class field initializers (`x: number = 0`) are refused because the IR field has no initializer and dropping it would change the constructed value. |
| Generic classes (`class Box<T>`) | P | P | X | Unconstrained class type parameters only (IR `type_parameters` on classes, scoped to the class). Python `Generic[T]`; Rust `struct Box<T>` + `impl<T: Clone>`. Behavior-tested with number and string instantiations. Refused: constraints/defaults, generic methods, generic class + `implements` on Rust. `new Box<T>(..)` type arguments are inferred from the declared type, not read. |
| Python `Protocol` as a source | n/a | n/a | P | `class Shape(Protocol)` with stub methods lowers to an IR interface (Rust `trait`); a class that explicitly lists the Protocol as a base becomes `implements`. Behavior-tested against real Python (`behavior.rs`). Structural conformance without an explicit base is NOT inferred. Refused: data members, async methods, non-stub bodies, `ABC`. |
| Python generics as a source | n/a | n/a | P | `T = TypeVar("T")` with generic functions and `class Box(Generic[T])`; `Box[int]` annotations; behavior-tested against real Python (`behavior.rs`). Bounds, constraints, variance and cross-module TypeVars are refused. |
| Generic constraints (`T extends Shape`, `TypeVar(bound=Shape)`) | P | P | P | Bound must be an interface/Protocol in the same compilation. IR `bounds` on type parameters (validated); Rust `T: Shape`, Python `TypeVar("T", bound="Shape")`. Behavior-tested in TS (Node) and Python. Refused: primitive/class bounds, several bounds on Python, defaults, variance. |
| Interfaces (method signatures) | P | P | P | TS `interface` with only method signatures is a first-class IR `interface` declaration: Python `Protocol`, Rust `trait` (+ `impl Trait for Type`; parameters become `impl Trait`). Behavior-tested against Node (`ts_behavior.rs`). Rust refuses interface-typed fields/locals/returns and implementing methods that mutate fields; mixed data+method interfaces are refused. Interface `extends` is supported. Generic interfaces (`interface Sized<T>`) are modeled in the IR (scoped type parameters with optional bounds), rendered by Python as `Protocol[T]`, and by Rust as a generic `trait Sized<T>`; the `impl` instantiation is solved from the implementing method signatures (`impl Sized<String> for SizedText`, behavior-tested by compiling and running generated Rust). Refused in Rust: a bound on a generic interface (the IR records the bound without its type arguments), a generic interface extending another generic interface (same reason), and an instantiation the implementing methods cannot determine. Go refuses generic interfaces because Go forbids type parameters on interface declarations. Python `Protocol` classes are supported as a source (see that row); data members and non-stub bodies are refused. |
| Inheritance | P | X | X | Python target preserves base ordering (behavior-tested against Node); the subclass must inherit the parent constructor - an explicit subclass constructor calling `super(...)` is refused. Rust refuses inheritance. |
| Exceptions (`try`/`catch`/`throw`) | P | R | R | All three targets convert source-level `throw`/`try`/`catch`/`finally` with documented restrictions. Rust uses a panic-marker (`resume_unwind`/`catch_unwind`) and does not carry the thrown value, so a catch body that reads its binding is refused; Python raises `_UniversalThrown(v)` and re-raises non-source exceptions; Go wraps the body in `uniTry` closures with `recover`, so `return`/`break`/`continue` leaving the body are refused. Only source-level throws are caught; runtime errors abort or propagate. Behavior-tested against Node and Python (`go_backend.rs`, `behavior.rs`); the restrictions are recorded, not claimed as preserved. |
| `async`/`await` | P | X | X | TS `async f(): Promise<T>` lowers to an async function returning `T`; behavior-tested against Node via Python `asyncio` (`tests/ts_async.rs`). Rust has no generated async runtime and refuses. Python async is not yet supported as a source. |
| `while`, `for`, `for ... of` | P | P | P | Loop bindings are scoped. |
| `switch` without fallthrough | P | P | P | Lowered to `if`/`elif` or `if`/`else` chains. |
| `switch` with fallthrough | X | X | X | Refused. |
| `break` / `continue` | P | P | P | |

## Expression semantics

| Construct | TS-Py | TS-Rs | Py-Rs | Restriction / evidence |
|---|---|---|---|---|
| Non-boolean truthiness in conditions | R | R | R | The Rust backend accepts boolean conditions (comparisons, booleans, `!`, identifiers/locals declared boolean) and reproduces number and string truthiness where the languages agree (`n != 0` / `n != 0.0`, `!s.is_empty()`, including `length` conditions; behavior-tested against Node in `ts_behavior.rs`). Collection and optional truthiness is still refused in Rust because it differs. Array/collection truthiness is refused by the TypeScript frontend for conditions, `!` and `&&`/`\|\|` operands. Python truthiness (empty list is false) differs from JavaScript (empty array is true) in the Python target; number/string truthiness agrees and is behavior-tested. |
| `&&` / `\|\|` / `and` / `or` returning operands | R | X | X | Rust `&&`/`\|\|` are boolean-only: the Rust backend refuses them unless both operands are provably boolean (behavior-tested for boolean `and`/`or` in `behavior.rs`). The Python target keeps operand-returning semantics but uses Python truthiness; primitive operand-returning `&&`/`\|\|` is behavior-tested against Node, and collection operands are refused by the TypeScript frontend. |
| Division `/` | P | R | R | Rust emits `f64` division, matching Python/JavaScript float results for small numbers. Integer operands in the Python→Rust path go through a checked adapter: a zero divisor panics exactly where Python raises (behavior-tested in `behavior.rs`). TypeScript→Python division goes through a generated `_universal_div` helper that reproduces JavaScript's IEEE results for a zero divisor (`Infinity`/`-Infinity`/`NaN`, behavior-tested in `ts_behavior.rs`); Python sources keep native `ZeroDivisionError`. Float division by zero in the Python→Rust path still differs (`ZeroDivisionError` in Python versus infinity in Rust); a literal zero divisor is refused there. |
| `%` (modulo / remainder) | P | P | P | Two IR operators keep the source meaning: `modulo` is floor modulo (Python `%`, sign of the divisor) and `remainder` is truncating (JavaScript/Go/Rust `%`, sign of the dividend). Python `%` lowers to `modulo`, TypeScript/JavaScript/Go `%` to `remainder`. Python target: `modulo` is native `%`; `remainder` uses a generated `_universal_rem` helper (one evaluation per operand). Rust target: both go through the checked numeric adapter (`rem` floors, `rem_trunc` truncates; integer `MIN % -1` cannot overflow, a zero divisor panics). Go target: `uniRemFloor`/`uniRemTrunc` generic helpers (`math.Mod` for floats). Behavior-tested with positive and negative operands against Python (behavior.rs) and Node/Go (ts_behavior.rs, go_frontend.rs, go_backend.rs). Refused: `%` on strings/booleans in TypeScript (JS coerces, Python formats), `%` on strings/booleans in Python, Go `%` on floats (Go rejects it), and a literal zero divisor for `modulo` in the Rust/Go targets (Python raises where float targets yield NaN). A runtime zero divisor fails in every target (panic/exception), except float `remainder` where NaN agrees. |
| Floor division `//` | n/a | n/a | P | IR `floor-divide` (Python `//`). Python target keeps native `//`; the Rust target emits `numeric::div_floor` (rounds toward negative infinity for integers and floats, raises/panics on a zero divisor and on `i64::MIN / -1` overflow); the Go target emits `uniDivFloor`. Behavior-tested against real Python for integers in `behavior.rs` (Rust) and `go_backend.rs` (Go), with float assertions in both generated programs. TypeScript has no `//` operator. |
| Integer width and overflow | R | R | R | Python integers are arbitrary precision; Rust uses fixed-width integers. Generated `+`, `-`, `*` go through a per-module checked adapter that panics with `integer overflow` instead of wrapping (tested in `tests/behavior.rs`); the result differs from Python only in that it fails where Python would produce a bigint. Integer literals that cannot fit `i64` are refused (`X`). |
| Indexing `value[index]` | P | R | R | Rust reads `Vec` elements through a checked `usize` conversion and clones the element (out-of-range panics; a literal negative index is refused because Python wraps and JavaScript yields `undefined`). Element types are not tracked and index assignment is refused in Rust. Go emits index assignment and aliases slices like Python (verified in `length.rs`). |
| String indexing and slicing | R | R | R | Python target string indexing works (code-point based, unlike JavaScript's UTF-16 units: a documented restriction for non-BMP text; `for..of` over a string has the same restriction). Rust renders a string index as `chars().nth(..)`, which is exact for Python sources (code points) and matches JavaScript only for BMP text (behavior-tested against Node in `ts_behavior.rs`); out of range panics as Python raises. Go refuses: Go indexes strings by byte, which is neither the source's character index nor a `string` result. Slicing is not represented and is refused. |
| String repetition (`s * n`) | X | X | X | No IR operator represents repetition; refused by the Python frontend instead of emitting an invalid numeric operation in Rust/Go. |
| String + non-string concatenation | X | X | X | JavaScript converts the other operand (`"v" + 2` is `"v2"`, booleans and null differ too) and Python raises `TypeError`; no target reproduces this, so both frontends refuse it. String+string concatenation converts. |
| Collection/object aliasing and mutation | R | X | X | Python/JavaScript assignment aliases heap values; the Python target keeps that (behavior-tested array aliasing in `ts_behavior.rs`). Rust moves non-`Copy` values: binding from an identifier with a non-`Copy` type, index assignment and map mutation are refused. Loops over `Vec` elements that are `Copy` or `String` iterate by reference (`.iter().copied()`/`.cloned()`), so the collection stays usable afterwards as in the source (behavior-tested in `behavior.rs`). |
| `None`/`null`/`undefined` equality | P | P | P | `x == None` lowers to `is_none()`/`is_some()`; optional returns of `None` and literals lower to `None`/`Some(..)`. Returning an identifier from an optional function is refused because it may already be an `Option`. JS `null` versus `undefined` identity is not preserved. |
| Identity (`is`, `===` on objects) | N | N | N | Not represented. |
| Membership (`in`) | n/a | n/a | P | Python `x in d` / `x in s` lowers to the IR `contains` node when the collection is a dict or set; the Rust target renders `contains_key`/`contains` (behavior-tested against real Python in `behavior.rs`, including `not in`). The Python target keeps native `in`. Membership on lists and strings is still refused (no target-neutral mapping is modeled). Go refuses `contains` because map/set types are not represented. TypeScript `Map.has`/`Set.has` is covered by the Map/Set member operations row. |
| Default arguments | X | X | X | Python and TypeScript frontends reject default parameter values (the IR cannot carry them; dropping one changes the function contract). |
| Unknown built-ins | X | X | X | Only documented built-ins convert. |
| JS `NaN` / infinities | X | X | X | `NaN` and `Infinity` are not resolvable identifiers: refused rather than approximated. IEEE-754 values that arise at runtime are preserved, but JavaScript number semantics are not fully modeled. |
| Loose versus strict equality | R | R | R | Same known primitive types on both sides convert (`==` equals `===` there) with behavior tests; mixed or unknown loose equality is refused because JavaScript coerces (`1 == "1"`), and `===` on objects/arrays is refused because JavaScript compares identity while the targets compare values. |
| Sparse arrays | X | X | X | A hole is a real `undefined` element in JavaScript; the frontend refuses instead of silently shortening the array. |
| Object literals | R | X | X | TypeScript object literals convert only for map-typed bindings (the Python target emits a dict); class-typed object literals are refused because the target would emit a dict where the class is expected. Rust refuses object literals; Python dict literals are refused on the Rust path (map iteration order). |
| Object key ordering | R | R | R | Rust maps are unordered; Python dictionaries and JS objects preserve insertion order. |
| Map and set expressions | R | R | X | IR `map`/`set` expressions hold entries in source order (never a `HashMap`). Python `{k: v}` with a non-string key and `{1, 2}` set literals lower to them and the Python target renders ordered `dict`/`set` literals (empty set is `set()`); a Python→Python unit test executes the output. Empty `new Map()`/`new Set()` lower to empty expressions. Rust renders only empty expressions (`HashMap::new()`/`HashSet::new()`; nothing to reorder) and refuses non-empty ones because `HashMap`/`HashSet` reorder and would silently change observable iteration; Go refuses map/set expressions because its map types are not represented. String-keyed dict literals stay the `object` expression (Python target only). Member operations on Map/Set are covered by their own row. |
| Local mutability metadata | P | P | P | `LocalBinding.mutable` records whether the source allows reassignment: TS `let`/`var`, Go `var`/`:=` and Python locals that are assigned again are `true`; `const` and never-rebound Python locals are `false`. Additive JSON field (absent means `false`, so old IR bytes are unchanged). Consumed by the Rust backend for `let mut` and to refuse assigning to a `const`/never-rebound binding instead of emitting non-compiling Rust (`tests/ownership.rs`). |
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
  truthiness edge cases (collections are refused; primitive truthiness agrees).
- Object/array aliasing in the Python target beyond the tested mutation case.
- Map iteration ordering (refused for Rust; the Python target keeps insertion
  order).
- Python arbitrary-precision arithmetic and Rust runtime overflow behavior
  (overflow fails loudly; it cannot keep computing like a bigint).
- Full property-based semantic comparison between source and generated code.

Every newly discovered semantic bug should become a minimized regression
fixture and either be fixed or explicitly refused. The Rust-lowering probes in
this audit found and closed: indexing, operand-returning logical operators,
literal zero divisors, non-`Copy` aliasing bindings, numeric conditions,
out-of-range integer literals, and `Option` equality/return handling. Each is
covered by a regression test in `universal-application`.

The behavioral audit added: checked integer division, borrowed `Vec`
iteration, `HashMap` reads, Python `not` on booleans, refusal of string
repetition/mixed concatenation, refusal of sparse arrays and default
parameters, refusal of loose equality across types and identity equality on
objects, and refusal of `!`/conditions on collections whose truthiness differs.
Each positive case runs the source oracle against the generated target; each
refusal asserts that nothing is published (`behavior.rs`, `ts_behavior.rs`).

## Go target (from TypeScript, Python, JavaScript or Go sources)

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

## Java source language

Java is parsed with Tree-sitter Java in-process (no JDK is invoked by the compiler) and
lowered to the same IR, so the supported subset converts to Python, Rust and Go. Accepted:
a flat project of `class` declarations (fields, one constructor, instance methods,
`static` methods as module functions) and payload-free `enum` constants; `int`/`long`,
`double`, `boolean`, `String` and project class types; `static final` literal constants;
typed locals with initializers (`final` included), `if`/`else`, `while`, three-clause `for`,
`return`, `break`, `continue`, `=`, `+=`, `-=`, `*=`, `++`/`--` statements; arithmetic,
comparison, `&&`/`||`/`!`, calls, `new`, field access, `this`, and `==`/`!=` on
payload-free enums. A constructor whose body only copies same-named parameters into fields
is folded to an empty body because every backend initializes fields from constructor
parameters.

Refused with file:line:column (nothing is published): `package` and imports, interfaces,
records, annotations, nested types, generics, inheritance, `abstract` classes, lambdas,
`try`/`catch`/`throw`, arrays, `null`, `byte`/`short`/`char`/`float`, casts, `switch`,
ternaries, `instanceof`, labeled statements, `do`/`while`, the enhanced `for`, implicit
numeric widening between `int` and `double`, integer `/` (Java truncates toward zero),
`String` `==`/`!=` (Java compares references), field initializers, non-`final` static
fields, overloads, and `continue` in a `for` that has an update clause. Java integers wrap
on overflow while the backends fail loudly; programs that stay in range behave identically.
Verified against the real JDK (`javac`/`java`) in
`apps/universal-cli/tests/java_frontend.rs`; refusals publish nothing.

## Rust source language

Rust is parsed with Tree-sitter Rust (the MIT-licensed `tree-sitter-rust` 0.24
grammar, a documented native-FFI exception like the other grammars) in-process;
no rustc is invoked by the compiler, and rustc acts only as the test oracle.
Accepted: one flat Rust file per module (no `mod`, no `use`); named-field
structs (lowered to IR classes with a synthesized field constructor, like the
Go frontend), payload-free unit enums and type aliases; free functions with
typed parameters and return types; `i8`–`i64`/`u8`–`u64`/`isize`/`usize` as the
IR integer, `f32`/`f64` as the IR float, `bool`, `String`, `Vec<T>` as arrays
and `Option<T>` as optionals; a plain `&str` parameter maps to the IR string
type. Statements: `let`/`let mut` with initializers, assignment to locals and
fields (including `+=`, `-=`, `*=`, `/=`, `%=`), `if`/`else`, `while`, `for`
over ranges (`a..b`, `a..=b`) and over `Vec<T>` values, `return`, `break`,
`continue`, and a trailing tail expression as the function result. Expressions:
literals, identifiers, arithmetic/comparison/boolean operators (float-only `/`,
truncating `%` as the IR remainder), unary `-`/`!`, calls to subset functions,
struct literals as IR `new`, field access, `.len()` on `Vec<T>`, `.to_string()`
on strings, `String::from(..)`/`String::new()`, `Vec::new()` where a `Vec<T>`
is expected, `Some(..)`/`None` where an `Option<T>` is expected, and unit enum
variants (`Color::Red`). Syntax deeper than 200 levels is refused.

Refused with file:line:column (nothing is published): macros (any `!`
invocation, including `vec!`), generics and `where` clauses (other than
`Vec<T>`/`Option<T>`), traits, `impl` blocks and method calls beyond the
supported set, lifetimes and references other than `&str` parameters, closures,
`async`/`const`/`unsafe`/`extern` functions, attributes (including
`#[derive]`), `match`, indexing/slicing, casts (`as`), integer `/`, bitwise and
shift operators, `String::len()` (a byte count, unlike the targets), raw
strings and `char` literals, `f32`-suffixed literals, tuple/unit structs, enum
discriminants and payload variants, enum/struct/option equality (valid Rust
would need a refused `#[derive(PartialEq)]` for enums), `const`/`static` items,
modules and imports, assignment to immutable bindings, `continue` inside a
range `for` (it would skip the counter increment), and uninitialized `let`.
Fixed-width Rust integers wrap or panic on overflow depending on profile while
the backends fail loudly, and `f32` values widen to 64-bit floats; programs
that stay in range (and use exactly representable float values) behave
identically. Verified against rustc as the oracle in
`apps/universal-cli/tests/rust_frontend.rs`; refusals publish nothing.

## C source language

C is parsed with Tree-sitter C (the MIT-licensed `tree-sitter-c` 0.24 grammar)
in-process; no C compiler is invoked by the compiler, and `cc` acts only as
the test oracle when present. Accepted: function definitions and prototypes
(prototypes are skipped); file-scope `const` variables with literal
initializers used in their defining file; `void`, the `int`/`long` family
(including unsigned spellings), `float`/`double`, `_Bool`/`bool`, and
read-only `const char *` as the IR string; typed locals with initializers;
`=`, `+=`, `-=`, `*=`, `/=` and `%=` over matching types; `++`/`--` as
statements and loop updates; `if`/`else`, `while`, three-clause `for`
(lowered to a `while` with the update appended, like the Java frontend),
`return`, `break`, `continue`; arithmetic/comparison/`&&`/`||`/`!` over
matching operand types (float-only `/`); calls to functions defined in the
project; and `?:` expressions.

Refused with file:line:column (nothing is published): pointers other than
`const char *`, arrays, structs, unions, enums, typedefs and other named
types, plain `char`, casts, `sizeof`, `switch`, `goto`, `do`, comma
expressions, macros and preprocessor directives other than `#include`,
mutable globals, uninitialized locals, multiple declarators, integer
division, float `%`, bitwise/shift operators, string comparison, mixed
int/float operands, `continue` inside a `for` with an update (it would skip
the update in the targets), and calls to undefined functions. C integers
wrap on overflow while the backends fail loudly; programs that stay in
range behave identically. Verified against the generated Python/Rust/Go
drivers (and `cc` as oracle where available) in
`apps/universal-cli/tests/c_frontend.rs`; refusals publish nothing.

## C++ source language

C++ is parsed with Tree-sitter C++ (the MIT-licensed `tree-sitter-cpp` 0.23
grammar) in-process; no C++ compiler is invoked by the compiler, and `g++`
acts only as the test oracle when present. Accepted: the C subset (free
functions and prototypes, file-scope `const` literals, primitive types,
control flow, calls to defined functions, `?:`) plus `std::string` by value
or `const&` as the IR string, string concatenation with `+`, bare `string`
after a `using` declaration, and `using` declarations (skipped). Conditions
arrive wrapped in `condition_clause` nodes and are unwrapped. A
`continue` inside a `for` with an update is refused for the same reason as
in C.

Refused with file:line:column (nothing is published): classes, namespaces
and templates, pointers other than `const char *`, non-`const` references,
arrays, structs, unions, enums, typedefs and named types other than
`std::string`, plain `char`, casts, `sizeof`, `switch`, `goto`, `do`, comma
expressions, macros and preprocessor directives other than `#include`,
mutable globals, uninitialized locals, multiple declarators, integer
division, float `%`, bitwise/shift operators, string comparison, mixed
int/float operands, and calls to undefined functions (including stream and
library calls). Verified against the generated Python/Rust/Go drivers (and
`g++` as oracle where available) in
`apps/universal-cli/tests/cpp_frontend.rs`; refusals publish nothing.

## C# source language

C# is parsed with Tree-sitter C# (the MIT-licensed `tree-sitter-c-sharp` 0.25
grammar) in-process; no .NET runtime is invoked by the compiler, and the
.NET SDK acts only as the test oracle when present. Accepted: `using`
directives (skipped); classes with `const` fields (literal initializers,
read plainly or as `Class.Name`) and `static` methods, including
arrow-bodied methods; `void`, `int`/`long` and unsigned spellings,
`double`, `bool`, `string`, and `var` locals inferred from a typed
initializer; typed locals with initializers; `=`, `+=`, `-=`, `*=`, `/=`,
`%=` over matching types; `++`/`--` as statements or loop updates;
`if`/`else`, `while`, three-clause `for` (lowered to a `while` with the
update appended, like the Java/C/C++ frontends), `return`, `break`,
`continue`; arithmetic/comparison/`&&`/`||`/`!` over matching operand
types, string concatenation with `+`, calls to static methods
(unqualified or `Class.Method(...)`; method names are unique across the
project in this subset), and `?:` expressions.

Refused with file:line:column (nothing is published): namespaces,
structs, records, interfaces and enums; instance fields, methods,
constructors, properties and events; generics and overloads;
`ref`/`out`/`in`/`params` parameters; arrays and collections;
`float`/`char`/`object` and named types; casts; `switch` and `goto`;
mutable static fields; uninitialized locals; multiple declarators;
integer division, float `%`, bitwise/shift operators, string
comparison, mixed int/float operands, `continue` inside a `for` with
an update, and calls to undefined methods. C# integers wrap on
overflow while the backends fail loudly; programs that stay in range
behave identically. Verified against the generated Python/Rust/Go
drivers (and the .NET SDK as oracle where available) in
`apps/universal-cli/tests/csharp_frontend.rs`; refusals publish nothing.

## Kotlin source language

Kotlin is parsed with Tree-sitter Kotlin NG (the MIT-licensed
`tree-sitter-kotlin-ng` 1.1 grammar) in-process; no Kotlin/JVM runtime
is invoked by the compiler, and `kotlinc` acts only as the test oracle
when present. Accepted: top-level functions (block bodies, and
expression bodies with an explicit return type) and file-scope
`const val` constants with literal initializers; `Unit`,
`Int`/`Long` and unsigned spellings, `Double`, `Boolean`, `String`,
and nullable `T?` (a non-null value may initialize or be assigned to
a nullable binding); `val`/`var` locals with initializers, including
inferred types; `=`, `+=`, `-=`, `*=`, `/=`, `%=` over matching
types; `++`/`--` as statements; `if`/`else` as statements and as
expressions (both branches typed alike, with nullable promotion);
`while`; integer range loops `for (i in a..b)` (inclusive) and
`for (i in a until b)` (exclusive), desugared to a `while` with the
increment appended; `return`, `break`, `continue`; arithmetic,
comparison, `&&`, `||` and `!` over matching operand types, string
concatenation with `+`, calls to defined top-level functions by bare
name, and `const` reads. Function parameters are immutable, as in
Kotlin.

Refused with file:line:column (nothing is published): packages and
imports; classes, objects, interfaces, enums and extension
functions; generics; lambdas and function types; arrays and
collections; `Float`/`Char`/`Any` and named types; casts; `when`;
labels; string templates (including `$name` interpolation);
`null` literals; locals without initializers; non-`const` top-level
properties; default, named, spread and vararg arguments; `++/--`
nested inside expressions; integer division, float `%`,
bitwise/shift operators, string comparison, mixed int/float
operands, `continue` inside a range-for (it would skip the increment
in the targets), and calls to undefined functions such as
`println`. Range bounds are re-evaluated each iteration in the
lowering, so only pure bounds keep the source meaning. Kotlin
`Int` wraps on overflow while the backends fail loudly; programs
that stay in range behave identically. Verified against the
generated Python/Rust/Go drivers (and `kotlinc` as oracle where
available) in `apps/universal-cli/tests/kotlin_frontend.rs`;
refusals publish nothing.

## Dart source language

Dart is parsed with Tree-sitter Dart (the MIT-licensed
`tree-sitter-dart` 0.3 grammar) in-process; no Dart SDK runtime is
invoked by the compiler, and the Dart SDK acts only as the test
oracle when present. Accepted: top-level functions (block and
arrow bodies) and file-scope `const` constants with literal
initializers; `void`, `int`, `double`, `bool`, `String`, and
nullable `T?` (a non-null value may initialize or be assigned to a
nullable binding); typed locals and inferred `var`/`final` locals
with initializers, including single-line `final next = a + b;`
inside blocks; `=`, `+=`, `-=`, `*=`, `/=`, `%=` over matching
types; `++`/`--` as statements or loop updates; `if`/`else`,
`while`, three-clause `for` (lowered to a `while` with the update
appended, like the Java/C/C++/C# frontends), `return`, `break`,
`continue`; arithmetic, comparison, `==`/`!=`, `&&`, `||` and `!`
over matching operand types, string concatenation with `+`, `?:`
expressions, calls to defined top-level functions by bare name,
and `const` reads. Function parameters are immutable, as in Dart.

Refused with file:line:column (nothing is published): libraries
and imports; classes, extensions and mixins; generics; lambdas
and closures (including `(int x) => x + 1` values and calls through
them); cascades and collections (lists, maps, sets); `num`,
`dynamic` and `Object`, named types and type parameters; casts and
`is`/`as` type tests; `switch` statements and expressions;
await/async; string interpolation (including `${...}` and bare
`$name`); `null` literals; locals without initializers; non-`const`
top-level variables; named, optional and default arguments;
`~/` integer division, float `%`, bitwise/shift operators, string
comparison, mixed int/float operands, `continue` inside a `for`
with an update, and calls to undefined functions such as `print`.
Dart integers are arbitrary precision while the backends use
fixed-width integers; programs that stay in range behave
identically. Verified against the generated Python/Rust/Go
drivers (and the Dart SDK as oracle where available) in
`apps/universal-cli/tests/dart_frontend.rs`; refusals publish
nothing.

## Swift source language

Swift is parsed with Tree-sitter Swift (the MIT-licensed
`tree-sitter-swift` 0.7 grammar) in-process; no Swift/Xcode runtime
is invoked by the compiler, and `swiftc` acts only as the test
oracle when present. Accepted: top-level functions and file-scope
`let` constants with literal initializers; `Void`, `Int` and
fixed-width spellings, `Double`, `Bool`, `String`, and optional
`T?` (a non-optional value may initialize or be assigned to an
optional binding); `let`/`var` locals with initializers, including
inferred types; `=`, `+=`, `-=`, `*=`, `/=`, `%=` assignments;
`if`/`else`, `while`, integer range loops `for i in a...b`
(inclusive) and `for i in a..<b` (exclusive), desugared to a
`while` with the increment appended; `return`, `break`,
`continue`; arithmetic, comparison, equality, `&&`, `||` and `!`
over matching operand types, string concatenation with `+`, `?:`
expressions, calls to defined top-level functions by bare name
with unlabeled (`_`) arguments, and file-scope `let` reads.
Function parameters are immutable, as in Swift.

Refused with file:line:column (nothing is published): imports;
classes, structs, enums and protocols; extensions; generics;
closures (including trailing closures and calls through closure
values); `Float`/`Character`/`Any` and named types; casts and
`as`/`is` type tests; optional binding (`if let`/`while let`),
force-unwrap (`!`) and `nil` literals; `guard`, `switch` and `do`
statements; string interpolation (`\(...)`);
locals without initializers; computed properties; mutable
top-level `var`; labeled arguments and default parameter values;
integer division, float `%`, bitwise/shift operators, string
comparison, mixed int/float operands, `continue` inside a
range-for (it would skip the increment in the targets), and calls
to undefined functions such as `print`. An inclusive range whose
lower bound exceeds its upper bound traps in Swift; the lowering
iterates zero times, so such programs differ. Swift `Int` traps on
overflow like the backends fail loudly; programs that stay in
range behave identically. Verified against the generated
Python/Rust/Go drivers (and `swiftc` as oracle where available)
in `apps/universal-cli/tests/swift_frontend.rs`; refusals publish
nothing.

## Scala source language

Scala is parsed with Tree-sitter Scala (the MIT-licensed
`tree-sitter-scala` 0.26 grammar) in-process; no Scala/JVM runtime
is invoked by the compiler, and `scalac` acts only as the test
oracle when present. Accepted: a single top-level `object` per
file holding typed functions with an explicit return type and
`val` constants with literal initializers; `Unit`, `Int`/`Long`
and narrower spellings, `Double`, `Boolean`, `String`; `val`
immutable and `var` mutable locals with initializers, including
inferred types; `=` and `+=`, `-=`, `*=`, `/=`, `%=` assignments
(compound assignments arrive as infix expressions); `if`/`else`
as statements and as expressions; `while`; integer range loops
`for (i <- a to b)` (inclusive) and `for (i <- a until b)`
(exclusive), desugared to a `while` with the increment appended;
`return`; block tail expressions as the function result
(`val`/`var` definitions, assignments and loops as statements);
arithmetic (including negative integer literals such as `-1`),
comparison, equality, `&&`, `||` and `!` over matching operand
types, string concatenation with `+`, calls to defined functions
by bare name, and object `val` reads. Function parameters are
immutable, as in Scala.

Refused with file:line:column (nothing is published): packages
and imports; classes, traits, enums and multiple top-level
objects; generics and curried parameter lists; lambdas (including
calls through lambda values); collections; `Float`/`Char`/`Any`
and named types; pattern matching (`match`); `null` literals;
string interpolation (`s"..."`, `f"..."`); triple-quoted strings;
locals without initializers; inferred (unannotated) function
return types; object-level `var`; named, default and vararg
arguments; for-comprehension guards/filters and multiple
enumerators; integer division (`Int / Int`), float `%`,
bitwise/shift operators, string comparison, mixed int/float
operands, and calls to undefined functions such as `println`.
Scala `Int` wraps on overflow while the backends fail loudly;
programs that stay in range behave identically. Verified against
the generated Python/Rust/Go drivers (and `scalac` as oracle where
available) in `apps/universal-cli/tests/scala_frontend.rs`;
refusals publish nothing.

## Zig source language

Zig is parsed with Tree-sitter Zig (the MIT-licensed
`tree-sitter-zig` 2.0 grammar) in-process; no Zig toolchain is
invoked by the compiler, and `zig run` acts only as the test oracle
when present. Accepted: top-level functions and file-scope `const`
constants with literal initializers; `void`, `bool`, signed/unsigned
integers, `f16`/`f32`/`f64`, and `[]const u8` strings; `const`
immutable and `var` mutable locals with initializers, including
inferred types; `=`, `+=`, `-=`, `*=`, `/=`, `%=` assignments (the
`%=` form is refused; use `@rem`); `if`/`else` as statements and as
expressions; `while`; integer range loops `for (a..b) |i|`
(half-open) and `for (a..=b) |i|` (inclusive), desugared to a
`while` with the increment appended; `return`, `break`, `continue`;
arithmetic, comparison, `and`/`or`/`!` over matching operand
types, string concatenation with `++`, `@rem` on integers, calls
to defined top-level functions by bare name, and `const` reads.
Function parameters are mutable variables, as in Zig.

Refused with file:line:column (nothing is published): structs,
enums and unions; comptime blocks and comptime parameters;
error-valued functions and `try`; pointers and arrays; slices
other than `[]const u8`; `defer`/`errdefer`; `@mod` and every
other `@builtin`; labeled blocks and loops; capturing a loop index
alongside the value; locals without initializers; non-`const`
top-level variables; `pub` is accepted and ignored, other function
modifiers (`inline`, `extern`, ...) are refused; `%` and `%=` (use
`@rem`); integer division, float remainder via `%`, bitwise/shift
operators, string comparison, mixed int/float operands, `null`/
`undefined` literals, `continue` inside a range-for (it would skip
the increment in the targets), and calls to undefined functions
such as `std.debug.print`. Zig integers are explicitly sized and
checked in safe builds; programs that stay in range behave
identically. Verified against the generated Python/Rust/Go
drivers (and `zig run` as oracle where available) in
`apps/universal-cli/tests/zig_frontend.rs`; refusals publish
nothing.

## PHP source language

PHP is parsed with Tree-sitter PHP (the MIT-licensed
`tree-sitter-php` 0.26 pure-PHP grammar) in-process; no PHP
runtime is invoked by the compiler, and the PHP interpreter acts
only as the test oracle when present. Accepted: top-level typed
functions with an explicit return type and file-scope `const`
constants with literal initializers; `int`, `float`, `string`,
`bool`, `void`; locals declared by first assignment (type inferred
from the value, as in PHP) and reassignments, `+=`, `-=`, `*=`,
`/=`, `%=`; `++`/`--` as statements; `if`/`elseif`/`else`,
`while`, three-clause `for` (lowered to a `while` with the update
appended, like the Java/C/C++/C# frontends), `return`, `break`,
`continue`; arithmetic, comparison, `==`/`!=`/`===`/`!==`,
`&&`, `||` and `!` over matching operand types, string
concatenation with `.`, ternary expressions, calls to defined
top-level functions by bare name, and `const` reads. Parameters
and locals are reassignable, as in PHP.

Refused with file:line:column (nothing is published): classes,
interfaces, traits and namespaces; `use` imports; closures and
arrow functions; arrays and objects; references, variadics and
default parameter values; untyped parameters and untyped (missing)
return types; nullable and union types; string interpolation
(including variable variables); heredocs; `echo`/`print` output
statements; locals read before assignment; integer division (PHP
`/` always yields float, which the targets do not reproduce on
integers), float `%`, bitwise/shift operators, string comparison,
loose equality on strings, mixed int/float operands, `null`
literals, `continue` inside a `for` with an update, and calls to
undefined functions. PHP integers overflow to float while the
backends use fixed-width integers; programs that stay in range
behave identically. Verified against the generated
Python/Rust/Go drivers (and the PHP interpreter as oracle where
available) in `apps/universal-cli/tests/php_frontend.rs`;
refusals publish nothing.

## VB.NET source language

VB.NET is parsed with Tree-sitter VB.NET (the MIT-licensed
`tree-sitter-vbnet` 1.1 grammar) in-process; no .NET runtime is
invoked by the compiler, and the .NET SDK acts only as the test
oracle when present. Accepted: a single top-level `Module` holding
`Function` procedures and `Const` fields with literal
initializers; `Integer`/`Long` and narrower/unsigned spellings,
`Double`, `Boolean`, `String` (including `Dim` locals inferred
from their initializer); `Dim` locals with initializers, `=`,
`+=`, `-=`, `*=`, `/=`, `Mod=` assignments; `If`/`ElseIf`/`Else`,
`While`, inclusive `For i = a To b` (desugared to a `while` with
the increment appended), `Return`, `Exit For`/`Exit While`,
`Continue For`/`Continue While`; arithmetic, comparison,
`=`/`<>` equality, `AndAlso`/`OrElse`/`Not` over matching operand
types, string concatenation with `&`, the `If(...)` ternary form,
`Mod` remainder, calls to defined functions by bare name, and
`Const` reads. VB identifiers are case-insensitive; names are
preserved as written.

Refused with file:line:column (nothing is published): classes and
namespaces; `Sub` procedures in the subset (no return type);
properties and events; generics and lambdas; arrays and
collections; `Single`/`Decimal`/`Char`/`Object`/`Date` and named
types; casts; `Select Case`; `Try`; `With`; string interpolation;
non-short-circuit `And`/`Or`/`Xor` (use `AndAlso`/`OrElse`);
integer division (`\` operator — VB `/` on integers yields
`Double`, which the targets do not reproduce); float `Mod`;
bitwise/shift operators; string comparison; mixed int/float
operands; `Nothing` literals; uninitialized locals; `Static`
locals; `ByRef`/`ParamArray`/optional parameters; `Continue For`
inside a `For` loop (it would skip the increment in the targets);
and calls to undefined functions such as `Console.WriteLine`.
Named `Rem` is a VB comment keyword and cannot name a function.
VB integers wrap on overflow in unchecked contexts while the
backends fail loudly; programs that stay in range behave
identically. Verified against the generated Python/Rust/Go
drivers (and the .NET SDK as oracle where available) in
`apps/universal-cli/tests/vbnet_frontend.rs`; refusals publish
nothing.

## Objective-C source language

Objective-C is parsed with Tree-sitter Objective-C (the
MIT-licensed `tree-sitter-objc` 3.0 grammar) in-process; no
clang/Foundation runtime is invoked by the compiler, and clang
acts only as the test oracle on macOS when present. Accepted:
file-scope functions and `static const` constants with literal
initializers; `void`, integer spellings, `double`, `BOOL`, and
`NSString *`/`const char *` strings; typed locals with
initializers (`const` locals are immutable); `=`, `+=`, `-=`,
`*=` , `/=`, `%=` assignments, `++`/`--` as statements;
`if`/`else`, `while`, three-clause `for` (lowered to a `while`
with the update appended, like the C frontend), `return`,
`break`, `continue`; arithmetic, comparison, `==`/`!=`, `&&`,
`||` and `!` over matching operand types, ternary expressions,
calls to defined functions by bare name, and file-scope `const`
reads.

Refused with file:line:column (nothing is published): classes,
interfaces, protocols and implementations; message sends
(`[obj msg]` form, including `NSLog` calls); properties and
blocks (`^{...}`); collection and number literals (`@[]`, `@{}`,
`@(...)`); generics/lightweight generics; `float` and plain
`char`; pointers other than string pointers; casts; fixed
arrays; preprocessor directives (including `#import`/`#include`);
locals without initializers; multiple declarators; integer
division, float `%`, bitwise/shift operators, string comparison,
mixed int/float operands, `nil`/`NULL` literals, `continue`
inside a `for` with an update, and calls to undefined functions.
The `.mm` (Objective-C++) files are accepted by the same grammar
subset; C++-only constructs are refused by the same rules. C
integers wrap on overflow while the backends fail loudly;
programs that stay in range behave identically. Verified against
the generated Python/Rust/Go drivers (and clang/Foundation as
oracle on macOS where available) in
`apps/universal-cli/tests/objc_frontend.rs`; refusals publish
nothing.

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

## TypeScript project configuration (`tsconfig.json`)

When a `tsconfig.json` sits next to the sources it is read (as JSONC: comments and trailing commas
are accepted) and only the options that change what the converter reads are modeled:
`compilerOptions.allowJs` decides whether `.js`/`.mjs` files are part of the project (tsc's default
is `false`; without a tsconfig the converter keeps reading them). Options that would change which
file an import means (`baseUrl`, `paths`, `rootDirs`, `moduleSuffixes`, `noResolve`) and
project-shape keys (`extends`, `files`) are refused with a diagnostic instead of being ignored.
Type-checking and emit options (`strict`, `target`, `module`, `lib`, ...) are deliberately ignored:
the frontend neither type-checks nor emits, and relative imports resolve the same way.

## Incremental parse reuse

The three Tree-sitter frontends keep a bounded (64-entry) process-global cache of the last tree
parsed per (grammar, source path) and re-parse a changed file from it. The cached tree is first
informed of the text change through `Tree::edit` (minimal common-prefix/suffix edit), which is
required for correctness. Reuse is a pure optimization: imports, symbols and lowering run again
on the fresh trees, so changing one module's exports invalidates its dependents even when their
trees were reused (unit test with an unchanged importer). A determinism test compares the IR of a
reused parse with a cold parse of the same text; the module IR cache key still includes the whole
source fingerprint and frontend version, so cache state can never change published output.
