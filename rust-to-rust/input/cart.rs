pub fn add(a: i64, b: i64) -> i64 {
    a + b
}

pub fn total(n: i64) -> i64 {
    let mut sum = 0;
    let mut i = 1;
    while i <= n {
        sum += i;
        i += 1;
    }
    sum
}

pub fn greet(name: &str) -> String {
    let mut out = name.to_string();
    out += "!";
    out
}

pub fn classify(x: i64) -> String {
    if x > 0 {
        return "positive".to_string();
    } else if x < 0 {
        return "negative".to_string();
    }
    "zero".to_string()
}
