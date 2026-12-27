pub struct Counter {
    total: i64,
    step: i64,
}

pub struct Point {
    x: i64,
    y: i64,
}

pub enum Color {
    Red,
    Green,
    Blue,
}

pub type Score = i64;

pub fn fib(n: i64) -> i64 {
    let mut a = 0;
    let mut b = 1;
    for _i in 0..n {
        let next = a + b;
        a = b;
        b = next;
    }
    a
}

pub fn area(w: f64, h: f64) -> f64 {
    w * h * 2.5
}

pub fn classify(n: i64) -> i64 {
    if n == 1 {
        return 10;
    } else if n == 2 {
        return 20;
    } else if n == 3 {
        return 30;
    }
    -1
}

pub fn sum_to(mut n: i64) -> i64 {
    let mut total = 0;
    while n > 0 {
        total += n;
        n -= 1;
    }
    total
}

pub fn sum_list(xs: Vec<i64>, limit: i64) -> i64 {
    let mut total = 0;
    for x in xs {
        if x > limit || x == 4 {
            continue;
        }
        total += x;
    }
    total
}

pub fn run(start: i64, step: i64) -> i64 {
    let mut c = Counter { total: start, step: step };
    c.total += c.step;
    c.total += c.step;
    c.total
}

pub fn point_sum(x: i64, y: i64) -> i64 {
    let p = Point { x: x, y: y };
    p.x + p.y
}

pub fn mix(a: f64, flag: bool) -> f64 {
    if flag && a > 1.0 {
        return a / 2.0;
    } else if !flag {
        return -a;
    }
    a
}

pub fn rem(a: i64, b: i64) -> i64 {
    a % b
}

pub fn greet(name: &str) -> String {
    let mut out = name.to_string();
    out += "!";
    out
}

pub fn total_len(xs: Vec<i64>) -> usize {
    xs.len()
}

pub fn pick(n: i64) -> Color {
    if n > 0 {
        return Color::Red;
    }
    Color::Green
}

pub fn default_color() -> Color {
    Color::Blue
}

pub fn bump_score(s: Score) -> Score {
    s + 1
}

pub fn is_big(n: i64) -> bool {
    n > 100
}

pub fn negate(flag: bool) -> bool {
    !flag
}
