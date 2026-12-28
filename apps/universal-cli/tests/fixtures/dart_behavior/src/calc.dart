const double scale = 2.5;

int add(int a, int b) {
  return a + b;
}

int fib(int n) {
  var a = 0;
  var b = 1;
  var i = 0;
  while (i < n) {
    final next = a + b;
    a = b;
    b = next;
    i++;
  }
  return a;
}

double area(double w, double h) {
  return w * h * scale;
}

int classify(int x) {
  if (x > 0) {
    return 1;
  } else if (x < 0) {
    return -1;
  }
  return 0;
}

int sumTo(int n) {
  var t = 0;
  for (var i = 1; i <= n; i++) {
    t += i;
  }
  return t;
}

int total(int n) {
  var sum = 0;
  var i = 1;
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

int isBig(int n) => n > 100 ? 1 : 0;

String greet(String name) {
  return name;
}

String shout(String name) {
  return name + '!';
}
