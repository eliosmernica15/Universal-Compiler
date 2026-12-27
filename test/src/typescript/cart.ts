export interface CartItem {
  label: string;
  price: number;
  quantity: number;
}

export function add(a: number, b: number): number {
  return a + b;
}

export function total(n: number): number {
  let sum: number = 0;
  let i: number = 1;
  while (i <= n) {
    sum = sum + i;
    i = i + 1;
  }
  return sum;
}

export function lineTotal(price: number, quantity: number): number {
  return price * quantity;
}

export function greet(name: string): string {
  return "hello " + name;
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
