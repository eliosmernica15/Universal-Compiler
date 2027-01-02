const scale: f64 = 2.5;

fn add(a: i64, b: i64) i64 {
    return a + b;
}

fn fib(n: i64) i64 {
    var a: i64 = 0;
    var b: i64 = 1;
    var i: i64 = 0;
    while (i < n) {
        const next = a + b;
        a = b;
        b = next;
        i += 1;
    }
    return a;
}

fn area(w: f64, h: f64) f64 {
    return w * h * scale;
}

fn classify(x: i64) i64 {
    if (x > 0) {
        return 1;
    } else if (x < 0) {
        return -1;
    }
    return 0;
}

fn sumTo(n: i64) i64 {
    var t: i64 = 0;
    for (1..n + 1) |i| {
        t += i;
    }
    return t;
}

fn total(n: i64) i64 {
    var sum: i64 = 0;
    var i: i64 = 1;
    while (i <= n) {
        sum += i;
        i += 1;
    }
    return sum;
}

fn rem(a: i64, b: i64) i64 {
    return @rem(a, b);
}

fn run(start: i64, step: i64) i64 {
    return add(add(start, step), step);
}

fn isBig(n: i64) i64 {
    return if (n > 100) 1 else 0;
}

fn greet(name: []const u8) []const u8 {
    return name;
}

fn shout(name: []const u8) []const u8 {
    return name ++ "!";
}
