static const double Scale = 2.5;

static long add(long a, long b) {
    return a + b;
}

static long fib(long n) {
    long a = 0;
    long b = 1;
    long i = 0;
    while (i < n) {
        long next = a + b;
        a = b;
        b = next;
        i++;
    }
    return a;
}

static double area(double w, double h) {
    return w * h * Scale;
}

static long classify(long x) {
    if (x > 0) {
        return 1;
    } else if (x < 0) {
        return -1;
    }
    return 0;
}

static long sumTo(long n) {
    long t = 0;
    for (long i = 1; i <= n; i++) {
        t += i;
    }
    return t;
}

static long total(long n) {
    long sum = 0;
    long i = 1;
    while (i <= n) {
        sum += i;
        i++;
    }
    return sum;
}

static long rem(long a, long b) {
    return a % b;
}

static long run(long start, long step) {
    return add(add(start, step), step);
}

static long isBig(long n) {
    return n > 100 ? 1 : 0;
}

static NSString *greet(NSString *name) {
    return name;
}
