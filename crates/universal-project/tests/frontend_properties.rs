//! Property and robustness tests for the TypeScript and Python frontends.
//!
//! Invariants: arbitrary or mutated input never panics; extraction is
//! deterministic; any IR a frontend does produce validates and survives a
//! strict JSON round trip.

use proptest::prelude::*;
use universal_core::{SemanticIr, StoredIrError, SEMANTIC_IR_SCHEMA_VERSION};
use universal_project::{
    extract_dart_semantic_ir, extract_go_semantic_ir, extract_java_semantic_ir,
    extract_kotlin_semantic_ir, extract_objc_semantic_ir, extract_php_semantic_ir,
    extract_python_semantic_ir, extract_rust_semantic_ir, extract_scala_semantic_ir,
    extract_swift_semantic_ir, extract_typescript_semantic_ir, extract_vbnet_semantic_ir,
    extract_zig_semantic_ir,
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

const JAVA_SEED: &str = "enum Color { RED, GREEN }\n\n\
class Counter {\n    private int total;\n    private int step;\n\n    Counter(int total, int step) {\n        this.total = total;\n        this.step = step;\n    }\n\n    int bump() {\n        this.total = this.total + this.step;\n        return this.total;\n    }\n}\n\n\
class Calc {\n    static final double Scale = 2.5;\n\n    static int fib(int n) {\n        int a = 0;\n        int b = 1;\n        for (int i = 0; i < n; i++) {\n            int next = a + b;\n            a = b;\n            b = next;\n        }\n        return a;\n    }\n\n    static double area(double w, double h) {\n        return w * h * Scale;\n    }\n\n    static int classify(int n) {\n        if (n == 1) {\n            return 10;\n        } else if (n == 2) {\n            return 20;\n        } else {\n            return -1;\n        }\n    }\n\n    static int sumTo(int n) {\n        int total = 0;\n        while (n > 0) {\n            total += n;\n            n--;\n        }\n        return total;\n    }\n\n    static Color pick(int n) {\n        if (n > 0) {\n            return Color.RED;\n        }\n        return Color.GREEN;\n    }\n}\n";

const RUST_SEED: &str = "pub struct Counter {\n    total: i64,\n    step: i64,\n}\n\n\
pub enum Color {\n    Red,\n    Green,\n}\n\n\
pub type Score = i64;\n\n\
pub fn fib(n: i64) -> i64 {\n    let mut a = 0;\n    let mut b = 1;\n    for _i in 0..n {\n        let next = a + b;\n        a = b;\n        b = next;\n    }\n    a\n}\n\n\
pub fn run(start: i64, step: i64) -> i64 {\n    let mut c = Counter { total: start, step: step };\n    c.total += c.step;\n    c.total\n}\n\n\
pub fn score_of(s: Score) -> Score {\n    s + 1\n}\n\n\
pub fn greet(name: &str) -> String {\n    let mut out = name.to_string();\n    out += \"!\";\n    out\n}\n\n\
pub fn pick(n: i64) -> Color {\n    if n > 0 {\n        return Color::Red;\n    }\n    Color::Green\n}\n\n\
pub fn sum_list(xs: Vec<i64>, limit: i64) -> i64 {\n    let mut total = 0;\n    for x in xs {\n        if x > limit {\n            continue;\n        }\n        total += x;\n    }\n    total\n}\n";

const KOTLIN_SEED: &str = "const val Scale = 2.5\n\n\
fun fib(n: Int): Int {\n    var a = 0\n    var b = 1\n    var i = 0\n    while (i < n) {\n        val next = a + b\n        a = b\n        b = next\n        i++\n    }\n    return a\n}\n\n\
fun area(w: Double, h: Double): Double {\n    return w * h * Scale\n}\n\n\
fun sumTo(n: Int): Int {\n    var t = 0\n    for (i in 1..n) {\n        t += i\n    }\n    return t\n}\n\n\
fun greet(name: String): String {\n    return name + \"!\"\n}\n";

const DART_SEED: &str = "const double scale = 2.5;\n\n\
int fib(int n) {\n  var a = 0;\n  var b = 1;\n  var i = 0;\n  while (i < n) {\n    final next = a + b;\n    a = b;\n    b = next;\n    i++;\n  }\n  return a;\n}\n\n\
double area(double w, double h) {\n  return w * h * scale;\n}\n\n\
int sumTo(int n) {\n  var t = 0;\n  for (var i = 1; i <= n; i++) {\n    t += i;\n  }\n  return t;\n}\n\n\
String greet(String name) {\n  return name + '!';\n}\n";

const SWIFT_SEED: &str = "let scale: Double = 2.5\n\n\
func fib(_ n: Int) -> Int {\n    var a = 0\n    var b = 1\n    var i = 0\n    while i < n {\n        let next = a + b\n        a = b\n        b = next\n        i += 1\n    }\n    return a\n}\n\n\
func area(_ w: Double, _ h: Double) -> Double {\n    return w * h * scale\n}\n\n\
func sumTo(_ n: Int) -> Int {\n    var t = 0\n    for i in 1...n {\n        t += i\n    }\n    return t\n}\n\n\
func greet(_ name: String) -> String {\n    return name + \"!\"\n}\n";

const SCALA_SEED: &str = "object Calc {\n  val Scale: Double = 2.5\n\n  def fib(n: Int): Int = {\n    var a = 0\n    var b = 1\n    var i = 0\n    while (i < n) {\n      val next = a + b\n      a = b\n      b = next\n      i += 1\n    }\n    a\n  }\n\n  def area(w: Double, h: Double): Double = w * h * Scale\n\n  def sumTo(n: Int): Int = {\n    var t = 0\n    for (i <- 1 to n) {\n      t += i\n    }\n    t\n  }\n\n  def greet(name: String): String = name + \"!\"\n}\n";

const ZIG_SEED: &str = "const scale: f64 = 2.5;\n\n\
fn fib(n: i64) i64 {\n    var a: i64 = 0;\n    var b: i64 = 1;\n    var i: i64 = 0;\n    while (i < n) {\n        const next = a + b;\n        a = b;\n        b = next;\n        i += 1;\n    }\n    return a;\n}\n\n\
fn area(w: f64, h: f64) f64 {\n    return w * h * scale;\n}\n\n\
fn sumTo(n: i64) i64 {\n    var t: i64 = 0;\n    for (1..n + 1) |i| {\n        t += i;\n    }\n    return t;\n}\n\n\
fn greet(name: []const u8) []const u8 {\n    return name ++ \"!\";\n}\n";

const PHP_SEED: &str = "<?php\nconst SCALE = 2.5;\n\n\
function fib(int $n): int {\n    $a = 0;\n    $b = 1;\n    $i = 0;\n    while ($i < $n) {\n        $next = $a + $b;\n        $a = $b;\n        $b = $next;\n        $i++;\n    }\n    return $a;\n}\n\n\
function area(float $w, float $h): float {\n    return $w * $h * SCALE;\n}\n\n\
function sumTo(int $n): int {\n    $t = 0;\n    for ($i = 1; $i <= $n; $i++) {\n        $t += $i;\n    }\n    return $t;\n}\n\n\
function greet(string $name): string {\n    return $name . \"!\";\n}\n";

const VBNET_SEED: &str = "Module Calc\n    Const Scale As Double = 2.5\n\n    Function Fib(n As Integer) As Integer\n        Dim a As Integer = 0\n        Dim b As Integer = 1\n        Dim i As Integer = 0\n        While i < n\n            Dim following = a + b\n            a = b\n            b = following\n            i += 1\n        End While\n        Return a\n    End Function\n\n    Function Area(w As Double, h As Double) As Double\n        Return w * h * Scale\n    End Function\n\n    Function SumTo(n As Integer) As Integer\n        Dim t As Integer = 0\n        Dim i As Integer = 0\n        For i = 1 To n\n            t += i\n        Next\n        Return t\n    End Function\n\n    Function Greet(name As String) As String\n        Return name & \"!\"\n    End Function\nEnd Module\n";

const OBJC_SEED: &str = "static const double Scale = 2.5;\n\n\
static long fib(long n) {\n    long a = 0;\n    long b = 1;\n    long i = 0;\n    while (i < n) {\n        long next = a + b;\n        a = b;\n        b = next;\n        i++;\n    }\n    return a;\n}\n\n\
static double area(double w, double h) {\n    return w * h * Scale;\n}\n\n\
static long sumTo(long n) {\n    long t = 0;\n    for (long i = 1; i <= n; i++) {\n        t += i;\n    }\n    return t;\n}\n\n\
static NSString *greet(NSString *name) {\n    return name;\n}\n";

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
        let input = vec![("m.ts".to_string(), source.clone().into_bytes())];
        let first = extract_typescript_semantic_ir(&input);
        let second = extract_typescript_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
            check_source_map(&a, "m.ts", &source);
        }
    }

    #[test]
    fn python_never_panics_and_is_deterministic(
        start in 0usize..400, len in 0usize..24, insert in "\\PC{0,16}"
    ) {
        let source = mutate(PY_SEED, start, len, &insert);
        let input = vec![("m.py".to_string(), source.clone().into_bytes())];
        let first = extract_python_semantic_ir(&input);
        let second = extract_python_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
            check_source_map(&a, "m.py", &source);
        }
    }

    #[test]
    fn go_never_panics_and_is_deterministic(
        start in 0usize..400, len in 0usize..24, insert in "\\PC{0,16}"
    ) {
        let source = mutate(GO_SEED, start, len, &insert);
        let input = vec![("m.go".to_string(), source.clone().into_bytes())];
        let first = extract_go_semantic_ir(&input);
        let second = extract_go_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
            check_source_map(&a, "m.go", &source);
        }
    }

    #[test]
    fn java_never_panics_and_is_deterministic(
        start in 0usize..600, len in 0usize..24, insert in "\\PC{0,16}"
    ) {
        let source = mutate(JAVA_SEED, start, len, &insert);
        let input = vec![("m.java".to_string(), source.clone().into_bytes())];
        let first = extract_java_semantic_ir(&input);
        let second = extract_java_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
            check_source_map(&a, "m.java", &source);
        }
    }

    #[test]
    fn rust_never_panics_and_is_deterministic(
        start in 0usize..600, len in 0usize..24, insert in "\\PC{0,16}"
    ) {
        let source = mutate(RUST_SEED, start, len, &insert);
        let input = vec![("m.rs".to_string(), source.clone().into_bytes())];
        let first = extract_rust_semantic_ir(&input);
        let second = extract_rust_semantic_ir(&input);
        prop_assert_eq!(first.is_ok(), second.is_ok());
        if let (Ok(a), Ok(b)) = (first, second) {
            prop_assert_eq!(serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
            check_ir(&a);
            check_source_map(&a, "m.rs", &source);
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic_either_frontend(bytes in proptest::collection::vec(any::<u8>(), 0..1024)) {
        let _ = extract_typescript_semantic_ir(&[("m.ts".to_string(), bytes.clone())]);
        let _ = extract_python_semantic_ir(&[("m.py".to_string(), bytes.clone())]);
        let _ = extract_go_semantic_ir(&[("m.go".to_string(), bytes.clone())]);
        let _ = extract_java_semantic_ir(&[("m.java".to_string(), bytes.clone())]);
        let _ = extract_rust_semantic_ir(&[("m.rs".to_string(), bytes)]);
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
    let java = extract_java_semantic_ir(&[("m.java".to_string(), JAVA_SEED.as_bytes().to_vec())])
        .expect("Java seed must be supported");
    check_ir(&java);
    let rust = extract_rust_semantic_ir(&[("m.rs".to_string(), RUST_SEED.as_bytes().to_vec())])
        .expect("Rust seed must be supported");
    check_ir(&rust);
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
fn generic_interface_ir_round_trips_and_its_type_parameter_is_scoped() {
    let source = "export interface Named { label(): string; }\n\
                  export interface Sized<T extends Named> { sizeOf(value: T): number; }\n\
                  export class Text implements Sized { sizeOf(value: string): number { return value.length; } }\n";
    let ir = extract_typescript_semantic_ir(&[("g.ts".to_string(), source.as_bytes().to_vec())])
        .expect("bounded generic interfaces are supported");
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    let sized = json["modules"][0]["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|declaration| declaration["name"] == "Sized")
        .unwrap();
    assert_eq!(sized["kind"]["type_parameters"][0]["name"], "T");
    assert_eq!(
        sized["kind"]["type_parameters"][0]["bounds"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let round_tripped: SemanticIr = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(round_tripped, ir);

    // Removing the declaration leaves dangling `T` references that must not validate.
    let mut tampered = json;
    let declarations = tampered["modules"][0]["declarations"]
        .as_array_mut()
        .unwrap();
    let sized = declarations
        .iter_mut()
        .find(|declaration| declaration["name"] == "Sized")
        .unwrap();
    sized["kind"]
        .as_object_mut()
        .unwrap()
        .remove("type_parameters");
    let tampered: SemanticIr = serde_json::from_value(tampered).unwrap();
    let validation = tampered.validate();
    assert!(!validation.is_valid());
    assert!(validation
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "invalid_type_reference"));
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
fn deeply_nested_java_input_does_not_overflow_the_stack() {
    for depth in [200usize, 5_000, 50_000] {
        let expression = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
        let source = format!("class A {{ static int f() {{ return {expression}; }} }}\n");
        // Either a clean refusal or a valid IR; never a crash.
        let _ = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || extract_java_semantic_ir(&[("m.java".to_string(), source.into_bytes())]))
            .unwrap()
            .join()
            .expect("Java frontend must not overflow the stack");
    }
}

#[test]
fn deeply_nested_rust_input_does_not_overflow_the_stack() {
    for depth in [200usize, 5_000, 50_000] {
        let expression = format!("{}1{}", "(".repeat(depth), ")".repeat(depth));
        let source = format!("pub fn f() -> i64 {{ {expression} }}\n");
        // Either a clean refusal or a valid IR; never a crash.
        let _ = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || extract_rust_semantic_ir(&[("m.rs".to_string(), source.into_bytes())]))
            .unwrap()
            .join()
            .expect("Rust frontend must not overflow the stack");
    }
}

#[test]
fn rust_support_profile_is_explicit() {
    // Positive: structs, a unit enum, an alias, ranges, Vec iteration, `&str`.
    let ir = extract_rust_semantic_ir(&[("m.rs".to_string(), RUST_SEED.as_bytes().to_vec())])
        .expect("the Rust seed is supported");
    check_ir(&ir);
    let json = serde_json::to_string(&ir).unwrap();
    assert!(json.contains("\"source_language\":\"rust\""), "{json}");
    assert!(
        json.contains("\"kind\":\"class\""),
        "structs become classes: {json}"
    );
    assert!(json.contains("\"kind\":\"enum\""), "unit enums: {json}");
    assert!(
        json.contains("rust-semantic-v1") || json.contains("module::m.rs::type::Score"),
        "{json}"
    );

    for (label, source) in [
        ("macro", "pub fn f() -> i64 { let xs = vec![1]; 0 }\n"),
        ("generic fn", "pub fn f<T>(x: T) -> T { x }\n"),
        ("generic struct", "pub struct B<T> { value: T }\n"),
        (
            "impl",
            "pub struct P { x: i64 }\nimpl P { pub fn get(&self) -> i64 { self.x } }\n",
        ),
        ("trait", "trait T { fn t(&self); }\n"),
        ("match", "pub fn f(n: i64) -> i64 { match n { _ => 1 } }\n"),
        ("indexing", "pub fn f(xs: Vec<i64>) -> i64 { xs[0] }\n"),
        (
            "closure",
            "pub fn f() -> i64 { let g = |x: i64| x; g(1) }\n",
        ),
        ("async", "pub async fn f() -> i64 { 1 }\n"),
        ("unsafe", "pub unsafe fn f() -> i64 { 1 }\n"),
        ("attribute", "#[derive(Debug)]\npub struct P { x: i64 }\n"),
        ("const item", "const MAX: i64 = 3;\n"),
        ("static item", "static NAME: &str = \"x\";\n"),
        ("import", "use std::vec::Vec;\n"),
        ("module", "mod inner { pub fn h() -> i64 { 1 } }\n"),
        ("reference param", "pub fn f(x: &i64) -> i64 { *x }\n"),
        (
            "lifetime param",
            "pub fn f(x: &'a str) -> String { x.to_string() }\n",
        ),
        ("cast", "pub fn f(n: i64) -> i64 { n as i64 }\n"),
        (
            "integer division",
            "pub fn f(a: i64, b: i64) -> i64 { a / b }\n",
        ),
        ("string len", "pub fn f(s: &str) -> usize { s.len() }\n"),
        ("char", "pub fn f() -> char { 'a' }\n"),
        (
            "immutable assign",
            "pub fn f() -> i64 { let x = 1; x = 2; x }\n",
        ),
        ("tuple struct", "pub struct P(i64);\n"),
        ("enum discriminant", "pub enum E { A = 1 }\n"),
        ("tuple variant", "pub enum E { A(i64) }\n"),
    ] {
        let result = extract_rust_semantic_ir(&[("m.rs".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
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

/// Every identified node must map back into the source it was lowered from: the
/// same source id, a non-inverted span inside the text, and unique node ids.
fn check_source_map(ir: &SemanticIr, path: &str, source: &str) {
    let map = ir.source_map();
    assert!(!map.is_empty(), "frontend emitted no source-mapped nodes");
    let mut ids = std::collections::BTreeSet::new();
    for entry in &map {
        assert_eq!(
            entry.span.source_id, path,
            "span points at another source: {entry:?}"
        );
        assert!(
            entry.span.start_byte <= entry.span.end_byte,
            "inverted span: {entry:?}"
        );
        assert!(
            entry.span.end_byte <= source.len() as u64,
            "span past the end of the source: {entry:?}"
        );
        assert!(
            entry.span.start_position(source) <= entry.span.end_position(source),
            "span positions invert: {entry:?}"
        );
        assert!(
            ids.insert(entry.node_id.clone()),
            "duplicate node id in source map: {}",
            entry.node_id
        );
    }
}

#[test]
fn frontend_source_maps_stay_inside_their_sources() {
    for (kind, source) in [
        ("ts", TS_SEED),
        ("py", PY_SEED),
        ("go", GO_SEED),
        ("java", JAVA_SEED),
        ("rs", RUST_SEED),
    ] {
        let path = format!("m.{kind}");
        let input = vec![(path.clone(), source.as_bytes().to_vec())];
        let ir = match kind {
            "go" => extract_go_semantic_ir(&input),
            "py" => extract_python_semantic_ir(&input),
            "java" => extract_java_semantic_ir(&input),
            "rs" => extract_rust_semantic_ir(&input),
            _ => extract_typescript_semantic_ir(&input),
        }
        .expect("seed must extract");
        check_source_map(&ir, &path, source);

        // Anonymous type spans are visited too, so the walk covers more than the ID map.
        let mut spans = 0;
        ir.walk_spans(&mut |_, _| spans += 1);
        assert!(
            spans > ir.source_map().len(),
            "{kind}: no type spans visited"
        );
    }
}

#[test]
fn stored_ir_policy_applies_to_frontend_output() {
    let ir = extract_python_semantic_ir(&[("m.py".to_string(), PY_SEED.as_bytes().to_vec())])
        .expect("Python seed must be supported");
    let mut value = serde_json::to_value(&ir).unwrap();
    assert_eq!(SemanticIr::from_stored_json_value(&value).unwrap(), ir);

    // An old schema is invalidated, not silently read as the current one.
    value["metadata"]["schema_version"] = serde_json::json!(SEMANTIC_IR_SCHEMA_VERSION - 1);
    assert_eq!(
        SemanticIr::from_stored_json_value(&value),
        Err(StoredIrError::OutdatedSchema {
            found: SEMANTIC_IR_SCHEMA_VERSION - 1,
            supported: SEMANTIC_IR_SCHEMA_VERSION,
        })
    );
}

#[test]
fn typescript_support_profile_is_explicit() {
    // Positive: aliased named imports resolve across files.
    let files = vec![
        (
            "shape.ts".to_string(),
            b"export interface Shape { area(): number; }\n".to_vec(),
        ),
        (
            "main.ts".to_string(),
            b"import { Shape as S } from \"./shape\";\nexport function f(s: S): number { return s.area(); }\n"
                .to_vec(),
        ),
    ];
    let ir = extract_typescript_semantic_ir(&files).expect("aliased named imports are supported");
    check_ir(&ir);

    // Negative: forms with no IR representation are refused, not silently dropped.
    for (label, source) in [
        ("any", "export function f(x: any): number { return 1; }\n"),
        (
            "unknown",
            "export function f(x: unknown): number { return 1; }\n",
        ),
        (
            "decorator",
            "@sealed\nexport class C { constructor(public n: number) {} }\n",
        ),
        (
            "dynamic import",
            "export function f(): number { const m = import(\"./x\"); return 1; }\n",
        ),
        (
            "namespace",
            "export namespace N { export const x: number = 1; }\n",
        ),
        (
            "export list",
            "function f(): number { return 1; }\nexport { f };\n",
        ),
        ("re-export", "export * from \"./x\";\n"),
        ("export const", "export const pi: number = 3;\n"),
        (
            "default import",
            "import X from \"./x\";\nexport function f(): number { return 1; }\n",
        ),
        (
            "namespace import",
            "import * as X from \"./x\";\nexport function f(): number { return 1; }\n",
        ),
        (
            "side-effect import",
            "import \"./x\";\nexport function f(): number { return 1; }\n",
        ),
        (
            "optional parameter",
            "export function f(x?: number): number { return 1; }\n",
        ),
        (
            "generic method",
            "export class C { m<T>(x: T): T { return x; } }\n",
        ),
    ] {
        let result =
            extract_typescript_semantic_ir(&[("m.ts".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn python_support_profile_is_explicit() {
    // Positive: package-relative import, dataclass and cross-file reference.
    let files = vec![
        ("pkg/__init__.py".to_string(), Vec::new()),
        (
            "pkg/model.py".to_string(),
            b"from dataclasses import dataclass\n\n@dataclass\nclass Point:\n    x: int\n    y: int\n"
                .to_vec(),
        ),
        (
            "pkg/use.py".to_string(),
            b"from .model import Point\n\ndef norm(p: Point) -> int:\n    return p.x + p.y\n"
                .to_vec(),
        ),
    ];
    let ir = extract_python_semantic_ir(&files).expect("relative package imports are supported");
    check_ir(&ir);

    for (label, source) in [
        (
            "function decorator",
            "def deco(f: int) -> int:\n    return f\n\n@deco\ndef f(x: int) -> int:\n    return x\n",
        ),
        (
            "match capture pattern",
            "def f(x: int) -> int:\n    match x:\n        case y:\n            return y\n",
        ),
        (
            "with",
            "def f() -> int:\n    with open(\"x\") as h:\n        return 1\n",
        ),
        (
            "comprehension",
            "def f(xs: list[int]) -> list[int]:\n    return [x for x in xs]\n",
        ),
        ("generator", "def f() -> int:\n    yield 1\n"),
        (
            "multiple except handlers",
            "def f(x: int) -> int:\n    try:\n        return x\n    except ValueError:\n        return 1\n    except TypeError:\n        return 2\n",
        ),
        (
            "star import",
            "from math import *\n\ndef f() -> float:\n    return sqrt(4.0)\n",
        ),
        (
            "dynamic import",
            "import importlib\n\ndef f() -> int:\n    m = importlib.import_module(\"os\")\n    return 1\n",
        ),
        ("star args", "def f(*args: int) -> int:\n    return 1\n"),
        ("default args", "def f(x: int = 1) -> int:\n    return x\n"),
        (
            "global",
            "x = 1\n\ndef f() -> int:\n    global x\n    return x\n",
        ),
        (
            "nested function",
            "def f() -> int:\n    def g() -> int:\n        return 1\n    return g()\n",
        ),
        (
            "metaclass",
            "class C(metaclass=type):\n    x: int\n",
        ),
        (
            "abstract base class",
            "from abc import ABC\n\nclass A(ABC):\n    x: int\n",
        ),
        (
            "tuple unpacking",
            "def f(pair: tuple[int, int]) -> int:\n    a, b = pair\n    return a\n",
        ),
        (
            "slice",
            "def f(xs: list[int]) -> list[int]:\n    return xs[1:]\n",
        ),
        (
            "f-string",
            "def f(n: int) -> str:\n    return f\"n={n}\"\n",
        ),
        (
            "loop else",
            "def f(xs: list[int]) -> int:\n    for x in xs:\n        if x > 0:\n            return x\n    else:\n        return 0\n",
        ),
        (
            "narrow except",
            "def f(x: int) -> int:\n    try:\n        return x\n    except ValueError:\n        return 1\n",
        ),
        (
            "raise from",
            "def f() -> int:\n    raise ValueError(\"x\") from None\n",
        ),
    ] {
        let result =
            extract_python_semantic_ir(&[("m.py".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn javascript_requires_jsdoc_types_and_esm() {
    let typed = "/** @param {number} a\n * @returns {number} */\nexport function double(a) { return a * 2; }\n";
    let ir = extract_typescript_semantic_ir(&[("m.js".to_string(), typed.as_bytes().to_vec())])
        .expect("JSDoc-typed JavaScript is supported");
    check_ir(&ir);

    // `@type` annotates class fields that the constructor does not re-declare.
    let field_typed = "export class Holder {\n  /** @type {number} */\n  value;\n  /** @param {number} v\n   * @returns {number} */\n  set(v) {\n    this.value = v;\n    return this.value;\n  }\n}\n";
    let ir =
        extract_typescript_semantic_ir(&[("m.js".to_string(), field_typed.as_bytes().to_vec())])
            .expect("field @type is supported");
    check_ir(&ir);
    assert!(serde_json::to_string(&ir).unwrap().contains("\"field\""));

    for (label, source) in [
        ("untyped", "export function double(a) { return a * 2; }\n"),
        (
            "commonjs require",
            "const m = require(\"./m\");\nmodule.exports = { m };\n",
        ),
        (
            "commonjs exports",
            "/** @type {number} */\nlet n = 1;\nexports.n = n;\n",
        ),
    ] {
        let result =
            extract_typescript_semantic_ir(&[("m.js".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn java_support_profile_is_explicit() {
    // Positive: classes, an enum, fields, a folded constructor, methods, loops.
    let ir = extract_java_semantic_ir(&[("m.java".to_string(), JAVA_SEED.as_bytes().to_vec())])
        .expect("the Java seed is supported");
    check_ir(&ir);

    for (label, source) in [
        ("import", "import java.util.List;\nclass A {}\n"),
        ("package", "package p;\nclass A {}\n"),
        ("generic class", "class Box<T> { T value; }\n"),
        ("inheritance", "class A {}\nclass B extends A {}\n"),
        ("interface", "interface I { int f(); }\n"),
        (
            "lambda",
            "class A { static int f() { int x = (y) -> y; return x; } }\n",
        ),
        (
            "try",
            "class A { static int f() { try { return 1; } finally { } } }\n",
        ),
        (
            "array",
            "class A { static int f(int[] xs) { return 1; } }\n",
        ),
        ("float", "class A { static float f() { return 1.0f; } }\n"),
        ("char", "class A { static char f() { return 'a'; } }\n"),
        ("null", "class A { static String f() { return null; } }\n"),
        (
            "string equality",
            "class A { static boolean f(String a, String b) { return a == b; } }\n",
        ),
        (
            "integer division",
            "class A { static int f(int a, int b) { return a / b; } }\n",
        ),
        (
            "mixed arithmetic",
            "class A { static double f(int a) { return a + 1.5; } }\n",
        ),
        (
            "cast",
            "class A { static double f(int a) { return (double) a; } }\n",
        ),
        (
            "switch",
            "class A { static int f(int n) { switch (n) { case 1: return 1; } return 0; } }\n",
        ),
        ("annotation", "@Deprecated\nclass A {}\n"),
    ] {
        let result =
            extract_java_semantic_ir(&[("m.java".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn java_constructor_folding_and_enum_members_are_structural() {
    let source = "enum Color { RED, GREEN }\n\
class Point {\n    private int x;\n\n    Point(int x) {\n        this.x = x;\n    }\n\n    int doubled() {\n        return x * 2;\n    }\n}\n\
class Use {\n    static Color pick(int n) {\n        if (n > 0) { return Color.RED; }\n        return Color.GREEN;\n    }\n\n    static int viaClass(int x) {\n        Point p = new Point(x);\n        return p.doubled();\n    }\n}\n";
    let ir = extract_java_semantic_ir(&[("m.java".to_string(), source.as_bytes().to_vec())])
        .expect("supported Java");
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    let declarations = json["modules"][0]["declarations"].as_array().unwrap();
    // Pure `this.x = x;` initialization folds away: backends initialize fields
    // from constructor parameters.
    let point = declarations
        .iter()
        .find(|declaration| declaration["name"] == "Point")
        .unwrap();
    let constructor = point["kind"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["name"] == "constructor")
        .unwrap();
    assert_eq!(
        constructor["kind"]["body"]["kind"]["statements"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // An implicit field read lowers to `this.x`, and enum members reference
    // the enum declaration.
    let text = json.to_string();
    assert!(text.contains("\"member\":\"x\""));
    assert!(text.contains("\"member\":\"RED\""));
    assert!(text.contains("module::m.java::enum::Color"));

    // A constructor that computes keeps its body for the targets to judge.
    let non_pure =
        "class P {\n    private int x;\n\n    P(int x) {\n        this.x = x + 1;\n    }\n}\n";
    let ir =
        extract_java_semantic_ir(&[("m.java".to_string(), non_pure.as_bytes().to_vec())]).unwrap();
    let json = serde_json::to_value(&ir).unwrap();
    let constructor = json["modules"][0]["declarations"][0]["kind"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["name"] == "constructor")
        .unwrap();
    assert_eq!(
        constructor["kind"]["body"]["kind"]["statements"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn python_literal_match_lowers_to_switch_and_dynamic_patterns_are_refused() {
    let source = "def classify(n: int) -> int:\n    match n:\n        case 1:\n            return 10\n        case 2.5:\n            return 25\n        case \"x\":\n            return 3\n        case _:\n            return 0\n";
    let ir = extract_python_semantic_ir(&[("m.py".to_string(), source.as_bytes().to_vec())])
        .expect("literal match patterns are supported");
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    let switch =
        &json["modules"][0]["declarations"][0]["kind"]["body"]["kind"]["statements"][0]["kind"];
    assert_eq!(switch["kind"], "switch");
    assert_eq!(switch["cases"].as_array().unwrap().len(), 4);
    assert_eq!(switch["cases"][0]["test"]["kind"]["value"]["value"], "1");
    assert!(
        switch["cases"][3]["test"].is_null(),
        "wildcard is the default case"
    );

    for (label, body) in [
        ("guard", "        case 1 if n > 0:\n            return 1\n"),
        ("capture", "        case x:\n            return 1\n"),
        (
            "class pattern",
            "        case int():\n            return 1\n",
        ),
        ("or pattern", "        case 1 | 2:\n            return 1\n"),
        ("singleton", "        case None:\n            return 1\n"),
        ("sequence", "        case [a, b]:\n            return 1\n"),
        (
            "unreachable after wildcard",
            "        case _:\n            return 1\n        case 1:\n            return 2\n",
        ),
    ] {
        let source = format!("def f(n: int) -> int:\n    match n:\n{body}");
        let result = extract_python_semantic_ir(&[("m.py".to_string(), source.into_bytes())]);
        assert!(result.is_err(), "{label} pattern should be refused");
    }
}

#[test]
fn typescript_priority_one_constructs_lower_to_ir() {
    let source = r#"export function flow(xs: number[]): number {
  let total: number = 0;
  for (const x of xs) {
    if (x > 0) {
      total = total + x;
    } else {
      total = total - 1;
    }
  }
  while (total > 100) {
    total = total - 10;
  }
  switch (total) {
    case 0:
      total = 1;
      break;
    default:
      total = total + 1;
      break;
  }
  try {
    total = total + 1;
  } catch (error) {
    total = 0;
  }
  return total;
}
"#;
    let ir = extract_typescript_semantic_ir(&[("m.ts".to_string(), source.as_bytes().to_vec())])
        .expect("bounded TypeScript control flow lowers");
    check_ir(&ir);
    let json = serde_json::to_string(&ir).unwrap();
    for kind in [
        "\"for-each\"",
        "\"while\"",
        "\"switch\"",
        "\"try\"",
        "\"if\"",
    ] {
        assert!(json.contains(kind), "missing {kind}: {json}");
    }
}

#[test]
fn python_priority_one_constructs_lower_to_ir() {
    let source = "from dataclasses import dataclass\nfrom enum import Enum, auto\n\nclass Color(Enum):\n    RED = auto()\n\n@dataclass\nclass Item:\n    name: str\n    count: int\n\ndef totals(xs: list[int]) -> int:\n    total: int = 0\n    for x in xs:\n        if x > 0:\n            total = total + x\n        elif x == 0:\n            total = total + 1\n        else:\n            total = total - 1\n    while total > 100:\n        total = total - 10\n    try:\n        total = total + 1\n    except Exception:\n        total = 0\n    finally:\n        total = total + 2\n    return total\n";
    let ir = extract_python_semantic_ir(&[("m.py".to_string(), source.as_bytes().to_vec())])
        .expect("bounded Python control flow lowers");
    check_ir(&ir);
    let json = serde_json::to_string(&ir).unwrap();
    for kind in [
        "\"for-each\"",
        "\"while\"",
        "\"try\"",
        "\"if\"",
        "\"enum\"",
        "\"class\"",
    ] {
        assert!(json.contains(kind), "missing {kind}: {json}");
    }
}

#[test]
fn local_mutability_is_recorded_from_source_declarations() {
    fn find_binding<'a>(value: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
        if let serde_json::Value::Object(map) = value {
            if let Some(binding) = map.get("kind").and_then(|kind| kind.get("binding")) {
                if binding.get("name").and_then(|value| value.as_str()) == Some(name) {
                    return Some(binding);
                }
            }
            for child in map.values() {
                if let Some(found) = find_binding(child, name) {
                    return Some(found);
                }
            }
        } else if let serde_json::Value::Array(items) = value {
            for child in items {
                if let Some(found) = find_binding(child, name) {
                    return Some(found);
                }
            }
        }
        None
    }
    fn find_binding_mut<'a>(
        value: &'a mut serde_json::Value,
        name: &str,
    ) -> Option<&'a mut serde_json::Value> {
        match value {
            serde_json::Value::Object(map) => {
                let is_binding = map
                    .get("kind")
                    .and_then(|kind| kind.get("binding"))
                    .and_then(|binding| binding.get("name"))
                    .and_then(|value| value.as_str())
                    == Some(name);
                if is_binding {
                    return map.get_mut("kind").and_then(|kind| kind.get_mut("binding"));
                }
                map.values_mut()
                    .find_map(|child| find_binding_mut(child, name))
            }
            serde_json::Value::Array(items) => items
                .iter_mut()
                .find_map(|child| find_binding_mut(child, name)),
            _ => None,
        }
    }

    let source = "export function f(n: number): number {\n  let a: number = n;\n  const b: number = 1;\n  a = a + b;\n  return a;\n}\n";
    let ir = extract_typescript_semantic_ir(&[("m.ts".to_string(), source.as_bytes().to_vec())])
        .unwrap();
    check_ir(&ir);
    let json = serde_json::to_value(&ir).unwrap();
    assert_eq!(find_binding(&json, "a").unwrap()["mutable"], true);
    // `const` is the default false and is not emitted, keeping old bytes stable.
    assert!(find_binding(&json, "b").unwrap().get("mutable").is_none());

    // A Python local that is assigned again becomes mutable.
    let python = "def f(n: int) -> int:\n    a: int = n\n    a = a + 1\n    return a\n";
    let ir =
        extract_python_semantic_ir(&[("m.py".to_string(), python.as_bytes().to_vec())]).unwrap();
    check_ir(&ir);
    let mut json = serde_json::to_value(&ir).unwrap();
    assert_eq!(find_binding(&json, "a").unwrap()["mutable"], true);

    // Strictness: a non-boolean `mutable` is rejected, not coerced.
    find_binding_mut(&mut json, "a").unwrap()["mutable"] = serde_json::json!("yes");
    assert!(serde_json::from_value::<SemanticIr>(json).is_err());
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
                "java" => (
                    format!("m{i}.java"),
                    format!("class C{i} {{\n    private int n;\n\n    C{i}(int n) {{\n        this.n = n;\n    }}\n\n    int bump() {{\n        this.n = this.n + 1;\n        return this.n;\n    }}\n}}\n\nclass T{i} {{\n    static int t(int n) {{\n        return n;\n    }}\n}}\n").into_bytes(),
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
                    "java" => extract_java_semantic_ir(input).map(|_| ()),
                    _ => extract_typescript_semantic_ir(input).map(|_| ()),
                };
                started.elapsed().as_secs_f64()
            })
            .fold(f64::MAX, f64::min)
    }
    for kind in ["go", "py", "ts", "java"] {
        // Both sizes exceed the bounded parse-tree cache (64 entries), so a
        // cached small case cannot skew the comparison. Quadratic growth would
        // be ~25x for 5x the modules; 15x leaves CI-noise margin while still
        // failing a real complexity regression.
        let small = project(kind, 100);
        let large = project(kind, 500);
        let ratio = best(kind, &large) / best(kind, &small);
        assert!(ratio < 15.0, "{kind}: 5x modules took {ratio:.1}x as long");
    }
}

#[test]
fn kotlin_support_profile_is_explicit() {
    // Positive: `const val`, loops, ranges, string concatenation.
    let ir = extract_kotlin_semantic_ir(&[("m.kt".to_string(), KOTLIN_SEED.as_bytes().to_vec())])
        .expect("the Kotlin seed is supported");
    check_ir(&ir);

    for (label, source) in [
        ("package", "package foo\nfun f(): Int { return 1 }\n"),
        (
            "import",
            "import kotlin.math.PI\nfun f(): Double { return PI }\n",
        ),
        ("class", "class Foo\n"),
        (
            "lambda",
            "fun f(): Int { val g = { x: Int -> x + 1 }; return g(1) }\n",
        ),
        (
            "string template",
            "fun f(x: Int): String { return \"v=$x\" }\n",
        ),
        (
            "integer division",
            "fun f(a: Int, b: Int): Int { return a / b }\n",
        ),
        ("undefined call", "fun f(): Int { return missing() }\n"),
        ("float type", "fun f(): Float { return 1.5f }\n"),
        (
            "when expression",
            "fun f(x: Int): Int { return when (x) { 1 -> 1 else -> 0 } }\n",
        ),
        (
            "mutable top-level var",
            "var X = 1\nfun f(): Int { return X }\n",
        ),
        ("generic function", "fun <T> id(x: T): T { return x }\n"),
        ("null literal", "fun f(): Int? { return null }\n"),
        (
            "string equality",
            "fun f(a: String, b: String): Boolean { return a == b }\n",
        ),
        (
            "mixed arithmetic",
            "fun f(a: Int): Double { return a + 1.5 }\n",
        ),
        ("untyped expression body", "fun f(a: Int) = a + 1\n"),
    ] {
        let result =
            extract_kotlin_semantic_ir(&[("m.kt".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn dart_support_profile_is_explicit() {
    let ir = extract_dart_semantic_ir(&[("m.dart".to_string(), DART_SEED.as_bytes().to_vec())])
        .expect("the Dart seed is supported");
    check_ir(&ir);

    for (label, source) in [
        ("import", "import 'dart:math';\nint f() { return 1; }\n"),
        ("library", "library foo;\nint f() { return 1; }\n"),
        ("class", "class Foo {}\n"),
        (
            "lambda",
            "int f() { final g = (int x) => x + 1; return g(1); }\n",
        ),
        ("interpolation", "String f(int x) { return 'v=$x'; }\n"),
        (
            "integer division",
            "int f(int a, int b) { return a ~/ b; }\n",
        ),
        ("undefined call", "int f() { return missing(); }\n"),
        ("num type", "num f() { return 1; }\n"),
        (
            "switch statement",
            "int f(int x) { switch (x) { case 1: return 1; } return 0; }\n",
        ),
        (
            "string equality",
            "bool f(String a, String b) { return a == b; }\n",
        ),
        ("mixed arithmetic", "double f(int a) { return a + 1.5; }\n"),
        ("null literal", "int? f() { return null; }\n"),
        (
            "mutable top-level var",
            "var x = 1;\nint f() { return x; }\n",
        ),
        ("generic function", "T id<T>(T x) { return x; }\n"),
    ] {
        let result =
            extract_dart_semantic_ir(&[("m.dart".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn swift_support_profile_is_explicit() {
    let ir = extract_swift_semantic_ir(&[("m.swift".to_string(), SWIFT_SEED.as_bytes().to_vec())])
        .expect("the Swift seed is supported");
    check_ir(&ir);

    for (label, source) in [
        (
            "import",
            "import Foundation\nfunc f() -> Int { return 1 }\n",
        ),
        ("struct", "struct Foo {}\n"),
        (
            "closure",
            "func f() -> Int { let g = { (x: Int) -> Int in return x + 1 }; return g(1) }\n",
        ),
        (
            "interpolation",
            "func f(_ x: Int) -> String { return \"v=\\(x)\" }\n",
        ),
        (
            "integer division",
            "func f(_ a: Int, _ b: Int) -> Int { return a / b }\n",
        ),
        ("undefined call", "func f() -> Int { return missing() }\n"),
        ("float type", "func f() -> Float { return 1.5 }\n"),
        (
            "optional binding",
            "func f(_ x: Int?) -> Int { if let y = x { return y }; return 0 }\n",
        ),
        (
            "string equality",
            "func f(_ a: String, _ b: String) -> Bool { return a == b }\n",
        ),
        (
            "mixed arithmetic",
            "func f(_ a: Int) -> Double { return Double(a) + 1.5 }\n",
        ),
        ("nil literal", "func f() -> Int? { return nil }\n"),
        (
            "mutable top-level var",
            "var x = 1\nfunc f() -> Int { return x }\n",
        ),
        (
            "switch statement",
            "func f(_ x: Int) -> Int { switch x { case 1: return 1; default: return 0 } }\n",
        ),
        ("print call", "func main() { print(1) }\n"),
    ] {
        let result =
            extract_swift_semantic_ir(&[("m.swift".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn scala_support_profile_is_explicit() {
    let ir = extract_scala_semantic_ir(&[("m.scala".to_string(), SCALA_SEED.as_bytes().to_vec())])
        .expect("the Scala seed is supported");
    check_ir(&ir);

    for (label, source) in [
        ("package", "package foo\nobject Calc {}\n"),
        ("import", "import scala.math.Pi\nobject Calc {}\n"),
        ("class", "class Foo\n"),
        ("two objects", "object A {}\nobject B {}\n"),
        (
            "lambda",
            "object Calc { def f(): Int = { val g = (x: Int) => x + 1; g(1) } }\n",
        ),
        (
            "interpolation",
            "object Calc { def f(x: Int): String = s\"v=$x\" }\n",
        ),
        (
            "integer division",
            "object Calc { def f(a: Int, b: Int): Int = a / b }\n",
        ),
        (
            "undefined call",
            "object Calc { def f(): Int = missing() }\n",
        ),
        ("float type", "object Calc { def f(): Float = 1.5f }\n"),
        (
            "pattern match",
            "object Calc { def f(x: Int): Int = x match { case 1 => 1 } }\n",
        ),
        (
            "string equality",
            "object Calc { def f(a: String, b: String): Boolean = a == b }\n",
        ),
        (
            "mixed arithmetic",
            "object Calc { def f(a: Int): Double = a + 1.5 }\n",
        ),
        ("null literal", "object Calc { def f(): String = null }\n"),
        (
            "mutable object var",
            "object Calc { var x = 1; def f(): Int = x }\n",
        ),
        (
            "println call",
            "object Calc { def main(): Unit = println(1) }\n",
        ),
        (
            "generic function",
            "object Calc { def id[T](x: T): T = x }\n",
        ),
    ] {
        let result =
            extract_scala_semantic_ir(&[("m.scala".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn zig_support_profile_is_explicit() {
    let ir = extract_zig_semantic_ir(&[("m.zig".to_string(), ZIG_SEED.as_bytes().to_vec())])
        .expect("the Zig seed is supported");
    check_ir(&ir);

    for (label, source) in [
        ("struct", "const P = struct { x: i64 };\n"),
        ("undefined call", "fn f() i64 { return missing(); }\n"),
        (
            "integer division",
            "fn f(a: i64, b: i64) i64 { return a / b; }\n",
        ),
        ("std call", "fn f() void { std.debug.print(\"x\", .{}); }\n"),
        (
            "string equality",
            "fn f(a: []const u8, b: []const u8) bool { return a.len == b.len; }\n",
        ),
        (
            "@mod builtin",
            "fn f(a: i64, b: i64) i64 { return @mod(a, b); }\n",
        ),
        (
            "mutable top-level var",
            "var x: i64 = 1;\nfn f() i64 { return x; }\n",
        ),
        (
            "comptime parameter",
            "fn f(comptime T: type, x: i64) i64 { return x; }\n",
        ),
        ("pointer parameter", "fn f(p: *i64) i64 { return p.*; }\n"),
        ("println call", "fn main() void { print(1); }\n"),
    ] {
        let result = extract_zig_semantic_ir(&[("m.zig".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn php_support_profile_is_explicit() {
    let ir = extract_php_semantic_ir(&[("m.php".to_string(), PHP_SEED.as_bytes().to_vec())])
        .expect("the PHP seed is supported");
    check_ir(&ir);

    for (label, source) in [
        ("class", "<?php\nclass Foo {}\n"),
        (
            "closure",
            "<?php\nfunction f(): int { $g = function(int $x): int { return $x + 1; }; return $g(1); }\n",
        ),
        (
            "interpolation",
            "<?php\nfunction f(int $x): string { return \"v=$x\"; }\n",
        ),
        (
            "integer division",
            "<?php\nfunction f(int $a, int $b): int { return $a / $b; }\n",
        ),
        (
            "undefined call",
            "<?php\nfunction f(): int { return missing(); }\n",
        ),
        (
            "untyped parameter",
            "<?php\nfunction f($a): int { return $a; }\n",
        ),
        (
            "array literal",
            "<?php\nfunction f(): array { return [1, 2]; }\n",
        ),
        (
            "echo statement",
            "<?php\nfunction f(): void { echo 1; }\n",
        ),
        (
            "string equality",
            "<?php\nfunction f(string $a, string $b): bool { return $a === $b; }\n",
        ),
        (
            "null return",
            "<?php\nfunction f(): ?string { return null; }\n",
        ),
    ] {
        let result =
            extract_php_semantic_ir(&[("m.php".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn vbnet_support_profile_is_explicit() {
    let ir = extract_vbnet_semantic_ir(&[("m.vb".to_string(), VBNET_SEED.as_bytes().to_vec())])
        .expect("the VB.NET seed is supported");
    check_ir(&ir);

    for (label, source) in [
        (
            "sub procedure",
            "Module Calc\n    Sub DoIt()\n    End Sub\nEnd Module\n",
        ),
        ("class", "Class Foo\nEnd Class\n"),
        (
            "lambda",
            "Module Calc\n    Function F() As Integer\n        Dim g = Function(x As Integer) x + 1\n        Return g(1)\n    End Function\nEnd Module\n",
        ),
        (
            "integer division",
            "Module Calc\n    Function F(a As Integer, b As Integer) As Integer\n        Return a \\ b\n    End Function\nEnd Module\n",
        ),
        (
            "undefined call",
            "Module Calc\n    Function F() As Integer\n        Return Missing()\n    End Function\nEnd Module\n",
        ),
        (
            "string comparison",
            "Module Calc\n    Function F(a As String, b As String) As Boolean\n        Return a = b\n    End Function\nEnd Module\n",
        ),
        (
            "non-short-circuit And",
            "Module Calc\n    Function F(a As Boolean, b As Boolean) As Boolean\n        Return a And b\n    End Function\nEnd Module\n",
        ),
        (
            "select case",
            "Module Calc\n    Function F(x As Integer) As Integer\n        Select Case x\n            Case 1\n                Return 1\n        End Select\n        Return 0\n    End Function\nEnd Module\n",
        ),
        (
            "uninitialized local",
            "Module Calc\n    Function F() As Integer\n        Dim x As Integer\n        Return x\n    End Function\nEnd Module\n",
        ),
        (
            "console write",
            "Module Calc\n    Sub Main()\n        Console.WriteLine(1)\n    End Sub\nEnd Module\n",
        ),
    ] {
        let result =
            extract_vbnet_semantic_ir(&[("m.vb".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}

#[test]
fn objc_support_profile_is_explicit() {
    let ir = extract_objc_semantic_ir(&[("m.m".to_string(), OBJC_SEED.as_bytes().to_vec())])
        .expect("the Objective-C seed is supported");
    check_ir(&ir);

    for (label, source) in [
        ("interface", "@interface Foo\n@end\n"),
        (
            "message send",
            "static NSString *f(NSString *n) { return [n uppercaseString]; }\n",
        ),
        (
            "float parameter",
            "static double f(float x) { return x; }\n",
        ),
        (
            "integer division",
            "static long f(long a, long b) { return a / b; }\n",
        ),
        (
            "undefined call",
            "static long f(void) { return missing(); }\n",
        ),
        (
            "string equality",
            "static BOOL f(NSString *a, NSString *b) { return a == b; }\n",
        ),
        (
            "pointer parameter",
            "static long f(long *p) { return *p; }\n",
        ),
        (
            "nslog call",
            "int main(void) { NSLog(@\"x\"); return 0; }\n",
        ),
        ("nil return", "static NSString *f(void) { return nil; }\n"),
        (
            "preprocessor",
            "#import <Foundation/Foundation.h>\nstatic long f(void) { return 1; }\n",
        ),
    ] {
        let result = extract_objc_semantic_ir(&[("m.m".to_string(), source.as_bytes().to_vec())]);
        assert!(result.is_err(), "{label} should be refused: {source}");
    }
}
