/**
 * @param {number} a
 * @param {number} b
 * @returns {number}
 */
export function add(a, b) {
  return a + b;
}

/**
 * @param {number} n
 * @returns {number}
 */
export function fib(n) {
  /** @type {number} */
  let a = 0;
  /** @type {number} */
  let b = 1;
  /** @type {number} */
  let i = 0;
  while (i < n) {
    /** @type {number} */
    const t = a + b;
    a = b;
    b = t;
    i = i + 1;
  }
  return a;
}

export class Counter {
  /**
   * @param {number} count
   */
  constructor(count) {
    this.count = count;
  }

  /**
   * @param {number} by
   * @returns {number}
   */
  bump(by) {
    this.count = this.count + by;
    return this.count;
  }
}

/**
 * @param {number} start
 * @param {number} by
 * @returns {number}
 */
export function run(start, by) {
  /** @type {Counter} */
  const c = new Counter(start);
  c.bump(by);
  return c.bump(by);
}
