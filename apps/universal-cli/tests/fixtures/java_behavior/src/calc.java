enum Color {
    RED,
    GREEN
}

class Counter {
    private int total;
    private int step;

    Counter(int total, int step) {
        this.total = total;
        this.step = step;
    }

    int bump() {
        this.total = this.total + this.step;
        return this.total;
    }

    void reset(int value) {
        this.total = value;
    }
}

class Calc {
    static final double Scale = 2.5;

    static int fib(int n) {
        int a = 0;
        int b = 1;
        for (int i = 0; i < n; i++) {
            int next = a + b;
            a = b;
            b = next;
        }
        return a;
    }

    static double area(double w, double h) {
        return w * h * Scale;
    }

    static int classify(int n) {
        if (n == 1) {
            return 10;
        } else if (n == 2) {
            return 20;
        } else {
            return -1;
        }
    }

    static int sumTo(int n) {
        int total = 0;
        while (n > 0) {
            total += n;
            n--;
        }
        return total;
    }

    static int remainder(int a, int b) {
        return a % b;
    }

    static int colorCode(int n) {
        Color c = pick(n);
        if (c == Color.RED) {
            return 1;
        }
        return 2;
    }

    static Color pick(int n) {
        if (n > 0) {
            return Color.RED;
        }
        return Color.GREEN;
    }

    static int counterBump(int a, int b) {
        Counter c = new Counter(a, b);
        return c.bump();
    }

    static int counterTwice(int a, int b) {
        Counter c = new Counter(a, b);
        c.bump();
        return c.bump();
    }

    static int counterReset(int a, int b, int r) {
        Counter c = new Counter(a, b);
        c.reset(r);
        return c.bump();
    }

    static int nestedSums(int n) {
        int total = 0;
        for (int i = 0; i < n; i++) {
            total += i;
        }
        for (int i = 0; i < n; i++) {
            total += i * 2;
        }
        return total;
    }

    static int shadow(int n) {
        int fib = n;
        return fib + fib(3);
    }

    static String greet(String name) {
        return "hello " + name;
    }
}
