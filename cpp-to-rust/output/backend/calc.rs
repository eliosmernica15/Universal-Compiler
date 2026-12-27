pub static Scale: f64 = 2.5;

pub fn add(a: i64, b: i64) -> i64 {
    return numeric::add(a, b);
}

pub fn area(w: f64, h: f64) -> f64 {
    return numeric::mul(numeric::mul(w, h), Scale);
}

pub fn classify(x: i64) -> i64 {
    if (x > 0) {
        return 1;
    }
    else {
        if (x < 0) {
            return -1;
        }
    }
    return 0;
}

pub fn fib(n: i64) -> i64 {
    let mut a: i64 = 0;
    let mut b: i64 = 1;
    let mut i: i64 = 0;
    while (i < n) {
        let next: i64 = numeric::add(a, b);
        a = b;
        b = next;
        i = numeric::add(i, 1);
    }
    return a;
}

pub fn greet(name: String) -> String {
    return name;
}

pub fn is_big(n: i64) -> i64 {
    return if (n > 100) { 1 } else { 0 };
}

pub fn rem(a: i64, b: i64) -> i64 {
    return numeric::rem_trunc(a, b);
}

pub fn run(start: i64, step: i64) -> i64 {
    return add(add(start, step), step);
}

pub fn shout(name: String) -> String {
    return format!("{}{}", name, String::from("!"));
}

pub fn sum_to(n: i64) -> i64 {
    let mut t: i64 = 0;
    let mut i: i64 = 1;
    while (i <= n) {
        t = numeric::add(t, i);
        i = numeric::add(i, 1);
    }
    return t;
}

pub fn total(n: i64) -> i64 {
    let mut sum: i64 = 0;
    let mut i: i64 = 1;
    while (i <= n) {
        sum = numeric::add(sum, i);
        i = numeric::add(i, 1);
    }
    return sum;
}

#[allow(dead_code)]
mod numeric {

    pub(super) trait Number: Copy {
        fn add(self, other: Self) -> Self;
        fn sub(self, other: Self) -> Self;
        fn mul(self, other: Self) -> Self;
        fn div_floor(self, other: Self) -> Self;
        fn rem(self, other: Self) -> Self;
        fn rem_trunc(self, other: Self) -> Self;
    }

    impl Number for i64 {
        fn add(self, other: Self) -> Self {
            self.checked_add(other).expect("integer overflow in addition")
        }
        fn sub(self, other: Self) -> Self {
            self.checked_sub(other).expect("integer overflow in subtraction")
        }
        fn mul(self, other: Self) -> Self {
            self.checked_mul(other).expect("integer overflow in multiplication")
        }
        fn div_floor(self, other: Self) -> Self {
            assert!(other != 0, "integer division by zero");
            let q = self.checked_div(other).expect("integer overflow in division");
            let r = self.wrapping_rem(other);
            if r != 0 && (r < 0) != (other < 0) { q - 1 } else { q }
        }
        fn rem(self, other: Self) -> Self {
            assert!(other != 0, "integer modulo by zero");
            let r = self.wrapping_rem(other);
            if r != 0 && (r < 0) != (other < 0) { r + other } else { r }
        }
        fn rem_trunc(self, other: Self) -> Self {
            assert!(other != 0, "integer modulo by zero");
            self.wrapping_rem(other)
        }
    }

    impl Number for f64 {
        fn add(self, other: Self) -> Self {
            self + other
        }
        fn sub(self, other: Self) -> Self {
            self - other
        }
        fn mul(self, other: Self) -> Self {
            self * other
        }
        fn div_floor(self, other: Self) -> Self {
            assert!(other != 0.0, "float division by zero");
            (self / other).floor()
        }
        fn rem(self, other: Self) -> Self {
            let r = self % other;
            if r != 0.0 && (r < 0.0) != (other < 0.0) { r + other } else { r }
        }
        fn rem_trunc(self, other: Self) -> Self {
            self % other
        }
    }

    pub(super) fn add<T: Number>(left: T, right: T) -> T {
        left.add(right)
    }

    pub(super) fn sub<T: Number>(left: T, right: T) -> T {
        left.sub(right)
    }

    pub(super) fn mul<T: Number>(left: T, right: T) -> T {
        left.mul(right)
    }

    pub(super) fn div_floor<T: Number>(left: T, right: T) -> T {
        left.div_floor(right)
    }

    pub(super) fn rem<T: Number>(left: T, right: T) -> T {
        left.rem(right)
    }

    pub(super) fn rem_trunc<T: Number>(left: T, right: T) -> T {
        left.rem_trunc(right)
    }

    /// Python integer division always produces a float and raises on a zero
    /// divisor; Rust float division would silently return infinity.
    pub(super) fn div_int(left: i64, right: i64) -> f64 {
        assert!(right != 0, "integer division or modulo by zero");
        left as f64 / right as f64
    }

    /// Python float division raises on a zero divisor; Rust returns infinity.
    pub(super) fn div_float(left: f64, right: f64) -> f64 {
        assert!(right != 0.0, "float division by zero");
        left / right
    }
}
