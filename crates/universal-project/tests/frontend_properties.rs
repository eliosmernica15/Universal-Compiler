//! Property and robustness tests for the TypeScript and Python frontends.
//!
//! Invariants: arbitrary or mutated input never panics; extraction is
//! deterministic; any IR a frontend does produce validates and survives a
//! strict JSON round trip.

use proptest::prelude::*;
use universal_core::SemanticIr;
use universal_project::{
    extract_go_semantic_ir, extract_python_semantic_ir, extract_typescript_semantic_ir,
};

const TS_SEED: &str = "export interface User { id: string; age: number; }\n\
export enum Role { Admin, Member }\n\
export function total(a: number, b: number): number {\n  let t: number = a;\n  while (t < b) { t = t + 1; }\n  return t;\n}\n\
export class Box { constructor(public value: number) {} get(): number { return this.value; } }\n";

const PY_SEED: &str = "from dataclasses import dataclass\nfrom enum import Enum, auto\n\n\
class Status(Enum):\n    OPEN = auto()\n\n\
@dataclass\nclass Order:\n    id: str\n    total: int\n\n\
def total_of(value: int) -> int:\n    total: int = 0\n    while value > 0:\n        total = total + value\n        value = value - 1\n    return total\n";

const GO_SEED: &str = "package p\n\nconst Scale float64 = 2.5\n\ntype Box struct {\n\tn int64\n}\n\nfunc (b *Box) Bump(by int64) int64 {\n\tb.n += by\n\treturn b.n\n}\n\nfunc Sum(limit int64) int64 {\n\tt := int64(0)\n\tfor i := int64(0); i < limit; i++ {\n\t\tt += i\n\t}\n\tswitch t {\n\tcase 1, 2:\n\t\treturn 3\n\tdefault:\n\t\treturn t\n\t}\n}\n";

fn check_ir(ir: &SemanticIr) {
    assert!(ir.validate().is_valid(), "frontend produced an invalid IR");
    let json = serde_json::to_string(ir).unwrap();
    let back: SemanticIr = serde_json::from_str(&json).unwrap();
    assert_eq!(serde_json::to_string(&back).unwrap(), json);
}

/// Replace a random byte range of `seed` with arbitrary text.
fn mutate(seed: &str, start: usize, len: usize, insert: &str) -> String {
    let bytes = seed.as_bytes();
    let start = start % (bytes.len() + 1);
    let end = (start + len % 24).min(bytes.len());
    let mut out = bytes[..start].to_vec();
    out.extend_from_slice(insert.as_bytes());
    out.extend_from_slice(&bytes[end..]);
    String::from_utf8_lossy(&out).into_owned()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn typescript_never_panics_and_is_deterministic(
        start in 0usize..400, len in 0usize..24, insert in "\\PC{0,16}"
    ) {
        let source = mutate(TS_SEED, start, len, &insert);
        let input = vec![("m.ts".to_string(), source.into_bytes())];
        let first = extract_typescript_semantic_ir(&input);
        let second = extract_typescript_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
        }
    }

    #[test]
    fn python_never_panics_and_is_deterministic(
        start in 0usize..400, len in 0usize..24, insert in "\\PC{0,16}"
    ) {
        let source = mutate(PY_SEED, start, len, &insert);
        let input = vec![("m.py".to_string(), source.into_bytes())];
        let first = extract_python_semantic_ir(&input);
        let second = extract_python_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
        }
    }

    #[test]
    fn go_never_panics_and_is_deterministic(
        start in 0usize..400, len in 0usize..24, insert in "\\PC{0,16}"
    ) {
        let source = mutate(GO_SEED, start, len, &insert);
        let input = vec![("m.go".to_string(), source.into_bytes())];
        let first = extract_go_semantic_ir(&input);
        let second = extract_go_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic_either_frontend(bytes in proptest::collection::vec(any::<u8>(), 0..1024)) {
        let _ = extract_typescript_semantic_ir(&[("m.ts".to_string(), bytes.clone())]);
        let _ = extract_python_semantic_ir(&[("m.py".to_string(), bytes.clone())]);
        let _ = extract_go_semantic_ir(&[("m.go".to_string(), bytes)]);
    }
}

#[test]
fn seed_programs_extract_valid_ir() {
    let ts = extract_typescript_semantic_ir(&[("m.ts".to_string(), TS_SEED.as_bytes().to_vec())])
        .expect("TypeScript seed must be supported");
    check_ir(&ts);
    let py = extract_python_semantic_ir(&[("m.py".to_string(), PY_SEED.as_bytes().to_vec())])
        .expect("Python seed must be supported");
    check_ir(&py);
    let go = extract_go_semantic_ir(&[("m.go".to_string(), GO_SEED.as_bytes().to_vec())])
        .expect("Go seed must be supported");
    check_ir(&go);
}

#[test]
fn generic_function_ir_round_trips_and_rejects_dangling_type_parameter() {
    let source = "export function identity<T>(x: T): T { return x; }\n";
    let ir = extract_typescript_semantic_ir(&[("g.ts".to_string(), source.as_bytes().to_vec())])
        .expect("unconstrained generic functions are supported");
    check_ir(&ir);
    let mut json: serde_json::Value = serde_json::to_value(&ir).unwrap();
    let function = &mut json["modules"][0]["declarations"][0]["kind"];
    assert_eq!(function["type_parameters"][0]["name"], "T");

    // Dropping the declaration must leave the `T` references invalid, not silently valid.
    function.as_object_mut().unwrap().remove("type_parameters");
    let tampered: SemanticIr = serde_json::from_value(json).unwrap();
    let validation = tampered.validate();
    assert!(!validation.is_valid());
    assert!(validation
        .diagnostics
        .iter()
        .any(|d| d.code == "invalid_type_reference"));
}

#[test]
fn constrained_generics_are_refused() {
    for source in [
        "export function f<T extends string>(x: T): T { return x; }\n",
        "export function f<T = string>(x: T): T { return x; }\n",
    ] {
        let result =
            extract_typescript_semantic_ir(&[("g.ts".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "constraint/default accepted: {source}");
    }
}

#[test]
fn type_parameter_is_not_visible_outside_its_function() {
    let source = "export function a<T>(x: T): T { return x; }\n\
                  export function b<U>(y: U): U { return y; }\n";
    let ir = extract_typescript_semantic_ir(&[("g.ts".to_string(), source.as_bytes().to_vec())])
        .unwrap();
    check_ir(&ir);
    let json = serde_json::to_string(&ir).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let declarations = &value["modules"][0]["declarations"];
    let a_param = declarations[0]["kind"]["type_parameters"][0]["id"]
        .as_str()
        .unwrap();
    let b_param = declarations[1]["kind"]["type_parameters"][0]["id"]
        .as_str()
        .unwrap();
    // Point `b`'s parameter type at `a`'s type parameter.
    let b_parameters = serde_json::to_string(&declarations[1]["kind"]["parameters"]).unwrap();
    let rewritten = json.replace(&b_parameters, &b_parameters.replace(b_param, a_param));
    assert_ne!(rewritten, json);
    let tampered: SemanticIr = serde_json::from_str(&rewritten).unwrap();
    let validation = tampered.validate();
    assert!(
        validation
            .diagnostics
            .iter()
            .any(|d| d.code == "invalid_type_reference"),
        "cross-function type parameter reference was accepted"
    );
}

const INTERFACE_SOURCE: &str = "export interface Shape { area(): number; }\n\
export class Sq implements Shape {\n  constructor(public side: number) {}\n  area(): number { return this.side * this.side; }\n}\n\
export function f(s: Shape): number { return s.area(); }\n";

fn interface_kind(json: &mut serde_json::Value) -> &mut serde_json::Value {
    json["modules"][0]["declarations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .map(|declaration| &mut declaration["kind"])
        .find(|kind| kind["kind"] == "interface")
        .expect("interface declaration present")
}

#[test]
fn interface_ir_round_trips_and_is_strictly_validated() {
    let ir = extract_typescript_semantic_ir(&[(
        "i.ts".to_string(),
        INTERFACE_SOURCE.as_bytes().to_vec(),
    )])
    .expect("interfaces with method signatures are supported");
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    let round_tripped: SemanticIr = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(round_tripped, ir);

    // Unknown keys on the interface are rejected by the strict deserializer.
    let mut tampered = json.clone();
    interface_kind(&mut tampered)["surprise"] = serde_json::json!(1);
    assert!(serde_json::from_value::<SemanticIr>(tampered).is_err());

    // A dangling `extends` target must fail validation.
    let mut dangling = json;
    interface_kind(&mut dangling)["extends"] = serde_json::json!(["nowhere"]);
    let dangling: SemanticIr = serde_json::from_value(dangling).unwrap();
    assert!(!dangling.validate().is_valid());
}

#[test]
fn interface_with_a_method_body_is_rejected_by_the_validator() {
    let ir = extract_typescript_semantic_ir(&[(
        "i.ts".to_string(),
        INTERFACE_SOURCE.as_bytes().to_vec(),
    )])
    .unwrap();
    let mut json = serde_json::to_value(&ir).unwrap();
    // Give the bodiless signature a body copied from the class method.
    let class_body = json["modules"][0]["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["kind"]["kind"] == "class")
        .unwrap()["kind"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "area")
        .unwrap()["kind"]["body"]
        .clone();
    assert!(!class_body.is_null());
    interface_kind(&mut json)["members"][0]["kind"]["body"] = class_body;
    let tampered: SemanticIr = serde_json::from_value(json).unwrap();
    let validation = tampered.validate();
    assert!(validation
        .diagnostics
        .iter()
        .any(|d| d.code == "invalid_interface_member"));
}

#[test]
fn unsupported_interface_forms_are_refused() {
    for (label, source) in [
        (
            "mixed data and methods",
            "export interface A { n: number; f(): number; }\n",
        ),
        (
            "generic interface",
            "export interface A<T> { f(): number; }\n",
        ),
        (
            "builtin method call",
            "export function f(s: string): number { return s.length(); }\n",
        ),
    ] {
        assert!(
            extract_typescript_semantic_ir(&[("x.ts".to_string(), source.as_bytes().to_vec())])
                .is_err(),
            "{label} should be refused"
        );
    }
}

const GENERIC_CLASS: &str = "export class Box<T> {\n  constructor(public value: T) {}\n  get(): T { return this.value; }\n}\n\
export function other(x: T): number { return 1; }\n";

#[test]
fn class_type_parameter_is_scoped_to_its_class() {
    // `T` is visible inside `Box` but must not leak to a sibling function.
    assert!(extract_typescript_semantic_ir(&[(
        "g.ts".to_string(),
        GENERIC_CLASS.as_bytes().to_vec()
    )])
    .is_err());
}

#[test]
fn generic_class_ir_round_trips_and_refuses_unsupported_forms() {
    let source = "export class Box<T> {\n  constructor(public value: T) {}\n  get(): T { return this.value; }\n}\n";
    let ir = extract_typescript_semantic_ir(&[("g.ts".to_string(), source.as_bytes().to_vec())])
        .expect("unconstrained generic classes are supported");
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    assert_eq!(
        json["modules"][0]["declarations"][0]["kind"]["type_parameters"][0]["name"],
        "T"
    );
    let round_tripped: SemanticIr = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(round_tripped, ir);

    // Removing the declaration leaves dangling references that must not validate.
    let mut tampered = json;
    tampered["modules"][0]["declarations"][0]["kind"]
        .as_object_mut()
        .unwrap()
        .remove("type_parameters");
    let tampered: SemanticIr = serde_json::from_value(tampered).unwrap();
    assert!(!tampered.validate().is_valid());

    for bad in [
        "export class B<T extends number> { constructor(public v: T) {} }\n",
        "export class B { constructor(public v: number) {}\n  m<T>(x: T): T { return x; } }\n",
    ] {
        assert!(
            extract_typescript_semantic_ir(&[("b.ts".to_string(), bad.as_bytes().to_vec())])
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn python_generics_round_trip_and_unsupported_forms_are_refused() {
    let source = "from typing import Generic, TypeVar\n\nT = TypeVar(\"T\")\n\n\nclass Box(Generic[T]):\n    value: T\n\n    def __init__(self, value: T) -> None:\n        self.value = value\n\n    def get(self) -> T:\n        return self.value\n\n\ndef identity(x: T) -> T:\n    return x\n";
    let ir = extract_python_semantic_ir(&[("g.py".to_string(), source.as_bytes().to_vec())])
        .expect("unconstrained Python generics are supported");
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    let round_tripped: SemanticIr = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(round_tripped, ir);
    let text = json.to_string();
    assert!(text.contains("type_param::T"));

    for (label, bad) in [
        (
            "bound TypeVar",
            "from typing import TypeVar\nT = TypeVar(\"T\", bound=int)\n\n\ndef f(x: T) -> T:\n    return x\n",
        ),
        (
            "constrained TypeVar",
            "from typing import TypeVar\nT = TypeVar(\"T\", int, str)\n\n\ndef f(x: T) -> T:\n    return x\n",
        ),
        (
            "abstract base class",
            "from abc import ABC\n\n\nclass A(ABC):\n    x: int\n",
        ),
    ] {
        assert!(
            extract_python_semantic_ir(&[("b.py".to_string(), bad.as_bytes().to_vec())]).is_err(),
            "{label} should be refused"
        );
    }
}

#[test]
fn bounded_type_parameters_round_trip_and_reject_dangling_bounds() {
    let source = "export interface Shape { area(): number; }\n\
export function total<T extends Shape>(s: T): number { return s.area(); }\n";
    let ir = extract_typescript_semantic_ir(&[("b.ts".to_string(), source.as_bytes().to_vec())])
        .expect("interface-bounded generics are supported");
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    let text = json.to_string();
    assert!(text.contains("\"bounds\""));
    let round_tripped: SemanticIr = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(round_tripped, ir);

    let mut tampered = json;
    let declarations = tampered["modules"][0]["declarations"]
        .as_array_mut()
        .unwrap();
    let function = declarations
        .iter_mut()
        .find(|d| d["kind"]["kind"] == "function")
        .unwrap();
    function["kind"]["type_parameters"][0]["bounds"] = serde_json::json!(["nowhere"]);
    let tampered: SemanticIr = serde_json::from_value(tampered).unwrap();
    assert!(!tampered.validate().is_valid());

    // Python: a Protocol bound lowers; a non-Protocol bound is refused.
    let python = "from typing import Protocol, TypeVar\n\n\nclass Shape(Protocol):\n    def area(self) -> int: ...\n\n\nS = TypeVar(\"S\", bound=Shape)\n\n\ndef f(s: S) -> int:\n    return s.area()\n";
    let ir = extract_python_semantic_ir(&[("p.py".to_string(), python.as_bytes().to_vec())])
        .expect("Protocol-bounded TypeVars are supported");
    check_ir(&ir);
    let not_protocol = "from typing import TypeVar\n\n\nclass Plain:\n    x: int\n\n\nS = TypeVar(\"S\", bound=Plain)\n\n\ndef f(s: S) -> int:\n    return 1\n";
    assert!(
        extract_python_semantic_ir(&[("q.py".to_string(), not_protocol.as_bytes().to_vec())])
            .is_err()
    );
}

#[test]
fn member_chain_method_calls_are_typed_through_class_fields() {
    let ok = "export interface Shape { area(): number; }\n\
              export class Sq implements Shape { constructor(public s: number) {} area(): number { return this.s * this.s; } }\n\
              export class Pair { constructor(public a: Sq) {} go(): number { return this.a.area(); } }\n\
              export function f(p: Pair): number { return p.a.area(); }\n";
    let ir =
        extract_typescript_semantic_ir(&[("m.ts".to_string(), ok.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
    // A chain through a primitive-typed field, or an unknown field, must be refused.
    for bad in [
        "export class P { constructor(public n: number) {} go(): number { return this.n.area(); } }\n",
        "export class P { constructor(public n: number) {} go(): number { return this.missing.area(); } }\n",
        "export function f(x: number): number { return x.y.area(); }\n",
    ] {
        let result = extract_typescript_semantic_ir(&[("m.ts".to_string(), bad.as_bytes().to_vec())]);
        assert!(result.is_err(), "accepted untyped chain: {bad}");
    }
}

#[test]
fn python_attribute_chain_calls_are_typed_through_class_fields() {
    let ok = "class Sq:\n    s: int\n    def __init__(self, s: int) -> None:\n        self.s = s\n    def area(self) -> int:\n        return self.s * self.s\n\n\
              class Pair:\n    a: Sq\n    def __init__(self, a: Sq) -> None:\n        self.a = a\n    def go(self) -> int:\n        return self.a.area()\n\n\
              def f(p: Pair) -> int:\n    return p.a.area()\n";
    let ir = extract_python_semantic_ir(&[("m.py".to_string(), ok.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
    for bad in [
        "class P:\n    n: int\n    def go(self) -> int:\n        return self.n.area()\n",
        "class P:\n    n: int\n    def go(self) -> int:\n        return self.missing.area()\n",
    ] {
        assert!(
            extract_python_semantic_ir(&[("m.py".to_string(), bad.as_bytes().to_vec())]).is_err(),
            "accepted untyped chain: {bad}"
        );
    }
}

#[test]
fn switch_case_keeps_every_statement() {
    let source = "export function f(n: number): number {\n  let r: number = 0;\n  switch (n) {\n    case 1:\n      r = 10;\n      r = r + 1;\n      break;\n    default:\n      r = 3;\n      break;\n  }\n  return r;\n}\n";
    let ir = extract_typescript_semantic_ir(&[("m.ts".to_string(), source.as_bytes().to_vec())])
        .unwrap();
    let json = serde_json::to_value(&ir).unwrap();
    let text = json.to_string();
    // The first case holds two assignments and the break: all must survive lowering.
    assert_eq!(text.matches("\"kind\":\"break\"").count(), 2, "{text}");
    assert_eq!(text.matches("\"kind\":\"assignment\"").count(), 3, "{text}");
}

#[test]
fn explicit_new_type_arguments_must_resolve() {
    let ok = "export class Box<T> { constructor(public v: T) {} }\n\
              export function f(): number { const b: Box<number> = new Box<number>(1); return b.v; }\n";
    let ir =
        extract_typescript_semantic_ir(&[("m.ts".to_string(), ok.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
    let bad = "export class Box<T> { constructor(public v: T) {} }\n\
               export function f(): number { const b: Box<number> = new Box<Nope>(1); return b.v; }\n";
    assert!(
        extract_typescript_semantic_ir(&[("m.ts".to_string(), bad.as_bytes().to_vec())]).is_err()
    );
}

#[test]
fn call_result_receivers_need_a_known_class_return_type() {
    let ts_ok =
        "export class S { constructor(public s: number) {} area(): number { return this.s; } }\n\
                 export function mk(n: number): S { return new S(n); }\n\
                 export function f(n: number): number { return mk(n).area(); }\n";
    let ir =
        extract_typescript_semantic_ir(&[("m.ts".to_string(), ts_ok.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
    let ts_bad = "export function n(): number { return 1; }\n\
                  export function f(): number { return n().area(); }\n";
    assert!(
        extract_typescript_semantic_ir(&[("m.ts".to_string(), ts_bad.as_bytes().to_vec())])
            .is_err()
    );
    let py_ok = "class S:\n    s: int\n    def __init__(self, s: int) -> None:\n        self.s = s\n    def area(self) -> int:\n        return self.s\n\n\
                 def mk(n: int) -> S:\n    return S(n)\n\n\
                 def f(n: int) -> int:\n    return mk(n).area()\n";
    let ir =
        extract_python_semantic_ir(&[("m.py".to_string(), py_ok.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
    let py_bad = "def n() -> int:\n    return 1\n\ndef f() -> int:\n    return n().area()\n";
    assert!(
        extract_python_semantic_ir(&[("m.py".to_string(), py_bad.as_bytes().to_vec())]).is_err()
    );
}

#[test]
fn comments_inside_blocks_and_classes_are_ignored() {
    let ts = "export class C {\n  // a comment in a class\n  constructor(public n: number) {}\n  /* block */\n  get(): number {\n    // inside a body\n    return this.n; // trailing\n  }\n}\n";
    let ir =
        extract_typescript_semantic_ir(&[("m.ts".to_string(), ts.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
    let py = "class C:\n    # in class\n    n: int\n\n    def __init__(self, n: int) -> None:\n        # in init\n        self.n = n\n\n    # before method\n    def get(self) -> int:\n        # in body\n        return self.n\n";
    let ir = extract_python_semantic_ir(&[("m.py".to_string(), py.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
}

#[test]
fn value_returning_function_requires_a_return_annotation() {
    assert!(extract_typescript_semantic_ir(&[(
        "m.ts".to_string(),
        b"export function f(a: number) { return a; }\n".to_vec()
    )])
    .is_err());
    assert!(extract_python_semantic_ir(&[(
        "m.py".to_string(),
        b"def f(a: int):\n    return a\n".to_vec()
    )])
    .is_err());
    // A genuinely value-less function needs none.
    assert!(extract_typescript_semantic_ir(&[(
        "m.ts".to_string(),
        b"export function g(a: number) { let b: number = a; b = 1; }\n".to_vec()
    )])
    .is_ok());
}

#[test]
fn deeply_nested_go_input_does_not_overflow_the_stack() {
    for depth in [200usize, 5_000, 50_000] {
        let expression = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
        let source = format!("package p\n\nfunc F() int64 {{\n\treturn {expression}\n}}\n");
        // Either a clean refusal or a valid IR; never a crash.
        let _ = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || extract_go_semantic_ir(&[("m.go".to_string(), source.into_bytes())]))
            .unwrap()
            .join()
            .expect("Go frontend must not overflow the stack");
    }
}

#[test]
fn deeply_nested_typescript_and_python_do_not_overflow_the_stack() {
    for depth in [200usize, 5_000, 50_000] {
        let expression = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
        let ts = format!("export function f(): number {{ return {expression}; }}\n");
        let py = format!("def f() -> int:\n    return {expression}\n");
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let _ = extract_typescript_semantic_ir(&[("m.ts".to_string(), ts.into_bytes())]);
                let _ = extract_python_semantic_ir(&[("m.py".to_string(), py.into_bytes())]);
            })
            .unwrap()
            .join()
            .expect("frontends must not overflow the stack");
    }
}

/// Complexity regression gate. Absolute timings are meaningless on shared machines, so
/// compare 5x the modules against 1x: linear growth gives ~5x, quadratic ~25x. The Go
/// frontend once scanned every file per struct (quadratic); this would have caught it.
#[test]
fn frontends_scale_roughly_linearly_with_module_count() {
    fn project(kind: &str, modules: usize) -> Vec<(String, Vec<u8>)> {
        (0..modules)
            .map(|i| match kind {
                "go" => (
                    format!("m{i}.go"),
                    format!("package p\n\ntype C{i} struct {{\n\tn int64\n}}\n\nfunc (c *C{i}) Bump(by int64) int64 {{\n\tc.n += by\n\treturn c.n\n}}\n\nfunc T{i}(n int64) int64 {{\n\treturn n\n}}\n").into_bytes(),
                ),
                "py" => (
                    format!("m{i}.py"),
                    format!("class C{i}:\n    n: int\n\n    def __init__(self, n: int) -> None:\n        self.n = n\n\ndef t{i}(n: int) -> int:\n    return n\n").into_bytes(),
                ),
                _ => (
                    format!("m{i}.ts"),
                    format!("export class C{i} {{ constructor(public n: number) {{}} }}\nexport function t{i}(n: number): number {{ return n; }}\n").into_bytes(),
                ),
            })
            .collect()
    }
    fn best(kind: &str, input: &[(String, Vec<u8>)]) -> f64 {
        (0..5)
            .map(|_| {
                let started = std::time::Instant::now();
                let _ = match kind {
                    "go" => extract_go_semantic_ir(input).map(|_| ()),
                    "py" => extract_python_semantic_ir(input).map(|_| ()),
                    _ => extract_typescript_semantic_ir(input).map(|_| ()),
                };
                started.elapsed().as_secs_f64()
            })
            .fold(f64::MAX, f64::min)
    }
    for kind in ["go", "py", "ts"] {
        let small = project(kind, 40);
        let large = project(kind, 200);
        let ratio = best(kind, &large) / best(kind, &small);
        assert!(ratio < 12.0, "{kind}: 5x modules took {ratio:.1}x as long");
    }
}
