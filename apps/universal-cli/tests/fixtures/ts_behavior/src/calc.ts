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

export enum Color {
  Red,
  Green,
  Blue,
}

export function pick(n: number): Color {
  if (n < 0) {
    return Color.Red;
  }
  if (n === 0) {
    return Color.Green;
  }
  return Color.Blue;
}

export function label(n: number): string {
  let c: Color = pick(n);
  if (c === Color.Red) {
    return "red";
  }
  if (c === Color.Green) {
    return "green";
  }
  return "blue";
}

export function identity<T>(x: T): T {
  return x;
}

export interface Named {
  label(): number;
}

export interface Shape extends Named {
  area(): number;
  scaled(factor: number): number;
}

export class Square implements Shape {
  constructor(public side: number) {}
  area(): number {
    return this.side * this.side;
  }
  scaled(factor: number): number {
    return this.side * factor;
  }
  label(): number {
    return this.side + 1;
  }
}

export function describe(s: Shape): number {
  return s.area() + s.scaled(2) + s.label();
}

export function run(side: number): number {
  const sq: Square = new Square(side);
  return describe(sq);
}

export class Box<T> {
  constructor(public value: T) {}
  get(): T {
    return this.value;
  }
  set(v: T): number {
    this.value = v;
    return 1;
  }
}

export function boxed_num(n: number): number {
  const b: Box<number> = new Box(n);
  b.set(n + 1);
  return b.get();
}

export function boxed_str(s: string): string {
  const b: Box<string> = new Box(s);
  b.set(s + "!");
  return b.get();
}

export function join2(a: string, b: string): string {
  const c: string = identity(a);
  return a + b + c;
}

export function total_area<T extends Shape>(s: T): number {
  return s.area() + s.scaled(3);
}

export function bounded(side: number): number {
  const sq: Square = new Square(side);
  return total_area(sq);
}
