#include <string>

static const double Scale = 2.5;

int add(int a, int b) {
    return a + b;
}

int fib(int n) {
    int a = 0;
    int b = 1;
    int i = 0;
    while (i < n) {
        int next = a + b;
        a = b;
        b = next;
        i++;
    }
    return a;
}

double area(double w, double h) {
    return w * h * Scale;
}

int classify(int x) {
    if (x > 0) {
        return 1;
    } else if (x < 0) {
        return -1;
    }
    return 0;
}

int sum_to(int n) {
    int t = 0;
    for (int i = 1; i <= n; i++) {
        t += i;
    }
    return t;
}

int total(int n) {
    int sum = 0;
    int i = 1;
    while (i <= n) {
        sum += i;
        i++;
    }
    return sum;
}

int rem(int a, int b) {
    return a % b;
}

int run(int start, int step) {
    return add(add(start, step), step);
}

int is_big(int n) {
    return n > 100 ? 1 : 0;
}

std::string greet(const std::string& name) {
    return name;
}

std::string shout(const std::string& name) {
    return name + "!";
}
