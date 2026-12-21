export function total(n: number): number {
  let sum: number = 0;
  let i: number = 1;
  while (i <= n) {
    sum = sum + i;
    i = i + 1;
  }
  return sum;
}

export function fib(n: number): number {
  if (n < 2) {
    return n;
  }
  return fib(n - 1) + fib(n - 2);
}

export function scale(x: number, factor: number): number {
  return x * factor - 0.5;
}

export function classify(x: number): string {
  if (x > 0) {
    return "positive";
  }
  if (x < 0) {
    return "negative";
  }
  return "zero";
}

export function greet(name: string): string {
  return "hello " + name;
}
