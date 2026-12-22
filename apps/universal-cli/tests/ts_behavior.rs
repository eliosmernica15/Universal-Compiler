//! Three-way behavioral comparison for TypeScript conversions: the TypeScript
//! source (run by Node, type stripping only) against the generated Python (real
//! interpreter) and the generated Rust (compiled with `rustc`). Output lines are
//! compared numerically when both sides are numbers, textually otherwise.

use std::path::{Path, PathBuf};
use std::process::Command;

enum Arg {
    Num(f64),
    Str(&'static str),
}

struct Case {
    function: &'static str,
    args: Vec<Arg>,
}

fn cases() -> Vec<Case> {
    use Arg::*;
    let c = |function, args| Case { function, args };
    vec![
        c("total", vec![Num(0.0)]),
        c("total", vec![Num(10.0)]),
        c("total", vec![Num(100.0)]),
        c("fib", vec![Num(0.0)]),
        c("fib", vec![Num(1.0)]),
        c("fib", vec![Num(15.0)]),
        c("scale", vec![Num(3.0), Num(2.0)]),
        c("scale", vec![Num(-1.5), Num(4.0)]),
        c("scale", vec![Num(0.0), Num(0.0)]),
        c("classify", vec![Num(5.0)]),
        c("classify", vec![Num(0.0)]),
        c("classify", vec![Num(-2.0)]),
        c("label", vec![Num(-3.0)]),
        c("label", vec![Num(0.0)]),
        c("label", vec![Num(7.0)]),
        c("identity", vec![Num(4.5)]),
        c("identity", vec![Str("z")]),
        c("greet", vec![Str("world")]),
        c("greet", vec![Str("")]),
        c("run", vec![Num(3.0)]),
        c("run", vec![Num(0.0)]),
        c("run", vec![Num(2.5)]),
        c("boxed_num", vec![Num(4.0)]),
        c("boxed_num", vec![Num(-1.5)]),
        c("boxed_str", vec![Str("hi")]),
        c("boxed_str", vec![Str("")]),
        c("bounded", vec![Num(2.0)]),
        c("bounded", vec![Num(-3.0)]),
        c("pair_total", vec![Num(3.0), Num(4.0)]),
        c("pair_total", vec![Num(-2.0), Num(0.5)]),
        c("holder_twice", vec![Num(2.5)]),
        c("holder_twice", vec![Num(-1.0)]),
        c("sw", vec![Num(1.0)]),
        c("sw", vec![Num(2.0)]),
        c("sw", vec![Num(7.0)]),
        c("fresh_area", vec![Num(1.5)]),
        c("fresh_area", vec![Num(-2.0)]),
        c("via_factory", vec![Num(2.0)]),
        c("via_factory", vec![Num(-0.5)]),
        c("join2", vec![Str("a"), Str("b")]),
        c("join2", vec![Str(""), Str("z")]),
    ]
}

fn render(case: &Case, string: impl Fn(&str) -> String, number: impl Fn(f64) -> String) -> String {
    let args = case
        .args
        .iter()
        .map(|a| match a {
            Arg::Num(n) => number(*n),
            Arg::Str(s) => string(s),
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{}({args})", case.function)
}

fn root() -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let r = std::env::temp_dir().join(format!(".universal-tsb-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&r).unwrap();
    r
}

fn convert(fixture: &Path, target: &str, out: &Path) {
    let result = Command::new(env!("CARGO_BIN_EXE_universal"))
        .arg("convert")
        .arg(fixture.join("src"))
        .arg("--spec")
        .arg(fixture.join(format!("specs/{target}.toml")))
        .arg("--output")
        .arg(out)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn lines(output: &std::process::Output, who: &str) -> Vec<String> {
    assert!(
        output.status.success(),
        "{who} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

#[test]
fn typescript_python_and_rust_agree_on_behavior() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("node not installed; skipping oracle comparison");
        return;
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts_behavior");
    let root = root();
    let cases = cases();

    // Oracle: TypeScript source executed by Node with type stripping.
    let mut ts = std::fs::read_to_string(fixture.join("src/calc.ts")).unwrap();
    for case in &cases {
        let call = render(case, |s| format!("{s:?}"), |n| format!("{n}"));
        ts.push_str(&format!("\nconsole.log({call});"));
    }
    std::fs::write(root.join("oracle.ts"), ts).unwrap();
    let node = Command::new("node")
        .args(["--experimental-transform-types", "--no-warnings"])
        .arg(root.join("oracle.ts"))
        .output()
        .unwrap();
    let expected = lines(&node, "node");
    assert_eq!(expected.len(), cases.len());

    // Generated Python.
    convert(&fixture, "python", &root.join("py"));
    let mut py = String::from("from calc import *\n");
    for case in &cases {
        py.push_str(&format!(
            "print({})\n",
            render(case, |s| format!("{s:?}"), |n| format!("{n}"))
        ));
    }
    std::fs::write(root.join("py/backend/driver.py"), py).unwrap();
    let python = Command::new("python3")
        .arg("-B")
        .arg(root.join("py/backend/driver.py"))
        .env_remove("PYTHONPATH")
        .current_dir(root.join("py/backend"))
        .output()
        .unwrap();
    let got_py = lines(&python, "python");

    // Generated Rust.
    convert(&fixture, "rust", &root.join("rs"));
    let library = Command::new("rustc")
        .args([
            "--edition=2021",
            "--crate-type=lib",
            "--crate-name=backend",
            "-A",
            "warnings",
        ])
        .arg("--out-dir")
        .arg(&root)
        .arg(root.join("rs/backend/lib.rs"))
        .output()
        .unwrap();
    assert!(
        library.status.success(),
        "{}",
        String::from_utf8_lossy(&library.stderr)
    );
    let mut rs = String::from("use backend::calc::*;\nfn main() {\n");
    for case in &cases {
        let call = render(
            case,
            |s| format!("String::from({s:?})"),
            |n| format!("{n:?}"),
        );
        rs.push_str(&format!("    println!(\"{{}}\", {call});\n"));
    }
    rs.push_str("}\n");
    std::fs::write(root.join("driver.rs"), rs).unwrap();
    let compile = Command::new("rustc")
        .args(["--edition=2021", "-A", "warnings", "-o"])
        .arg(root.join("driver_bin"))
        .arg("--extern")
        .arg(format!(
            "backend={}",
            root.join("libbackend.rlib").display()
        ))
        .arg(root.join("driver.rs"))
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let rust = Command::new(root.join("driver_bin")).output().unwrap();
    let got_rs = lines(&rust, "rust");

    // Generated Go: the generated files become `package main` next to a driver.
    let got_go = if Command::new("go").arg("version").output().is_ok() {
        convert(&fixture, "go", &root.join("go"));
        let gopath = root.join("gopkg");
        std::fs::create_dir(&gopath).unwrap();
        for entry in std::fs::read_dir(root.join("go/backend")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let contents = std::fs::read_to_string(&path).unwrap();
            std::fs::write(
                gopath.join(&name),
                contents.replace("package backend", "package main"),
            )
            .unwrap();
        }
        let mut driver = String::from("package main\n\nimport \"fmt\"\n\nfunc main() {\n");
        for case in &cases {
            let call = render(case, |s| format!("{s:?}"), |n| format!("float64({n:?})"));
            driver.push_str(&format!("\tfmt.Println({call})\n"));
        }
        driver.push_str("}\n");
        std::fs::write(gopath.join("driver.go"), driver).unwrap();
        let build = Command::new("go")
            .args(["build", "-o", "driver_bin", "."])
            .current_dir(&gopath)
            .env("GOFLAGS", "-mod=mod")
            .env("GOCACHE", root.join("gocache"))
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let go = Command::new(gopath.join("driver_bin")).output().unwrap();
        Some(lines(&go, "go"))
    } else {
        eprintln!("go not installed; skipping Go leg");
        None
    };

    for (index, case) in cases.iter().enumerate() {
        if let Some(got_go) = &got_go {
            assert!(
                same(&expected[index], &got_go[index]),
                "go differs for case {index} ({}): ts={} go={}",
                case.function,
                expected[index],
                got_go[index]
            );
        }
        assert!(
            same(&expected[index], &got_py[index]),
            "python differs for case {index} ({}): ts={} py={}",
            case.function,
            expected[index],
            got_py[index]
        );
        assert!(
            same(&expected[index], &got_rs[index]),
            "rust differs for case {index} ({}): ts={} rs={}",
            case.function,
            expected[index],
            got_rs[index]
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}
