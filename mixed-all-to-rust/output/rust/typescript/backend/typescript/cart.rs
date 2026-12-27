#[derive(Debug, Clone, PartialEq)]
pub struct CartItem {
    pub label: String,
    pub price: f64,
    pub quantity: f64,
}

pub fn add(a: f64, b: f64) -> f64 {
    return numeric::add(a, b);
}

pub fn classify(x: f64) -> String {
    if (x > 0.0) {
        return String::from("positive");
    }
    if (x < 0.0) {
        return String::from("negative");
    }
    return String::from("zero");
}

pub fn greet(name: String) -> String {
    return format!("{}{}", String::from("hello "), name);
}

pub fn lineTotal(price: f64, quantity: f64) -> f64 {
    return numeric::mul(price, quantity);
}

pub fn total(n: f64) -> f64 {
    let mut sum: f64 = 0.0;
    let mut i: f64 = 1.0;
    while (i <= n) {
        sum = numeric::add(sum, i);
        i = numeric::add(i, 1.0);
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
