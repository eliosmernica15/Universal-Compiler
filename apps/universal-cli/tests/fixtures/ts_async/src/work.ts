export async function double(x: number): Promise<number> {
  return x * 2;
}

export async function chain(x: number): Promise<number> {
  const a: number = await double(x);
  const b: number = await double(a);
  return a + b;
}

export async function label(x: number): Promise<string> {
  const d: number = await double(x);
  if (d > 10) {
    return "big";
  }
  return "small";
}
