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

export class Holder<T extends Shape> {
  constructor(public item: T) {}
  twice(): number {
    return this.item.area() + this.item.area();
  }
}

export class Pair {
  constructor(public left: Square, public right: Square) {}
  total(): number {
    return this.left.area() + this.right.area();
  }
}

export function pair_total(a: number, b: number): number {
  const p: Pair = new Pair(new Square(a), new Square(b));
  return p.total() + p.left.area();
}

export function holder_twice(s: number): number {
  const h: Holder<Square> = new Holder<Square>(new Square(s));
  return h.twice();
}

export function sw(n: number): number {
  let r: number = 0;
  switch (n) {
    case 1:
      r = 10;
      break;
    case 2:
      r = 20;
      break;
    default:
      r = 30;
      break;
  }
  return r;
}

export function fresh_area(s: number): number {
  return new Square(s).area();
}

export function make_square(s: number): Square {
  return new Square(s);
}

export function via_factory(s: number): number {
  return make_square(s).area() + make_square(s + 1).scaled(2);
}

export function rem(a: number, b: number): number {
  return a % b;
}

export function rem_mixed(a: number, b: number): number {
  return (a % b) * 10 + ((a * 3) % (b + 1));
}
