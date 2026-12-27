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
export function total(n) {
  /** @type {number} */
  let sum = 0;
  /** @type {number} */
  let i = 1;
  while (i <= n) {
    sum = sum + i;
    i = i + 1;
  }
  return sum;
}

/**
 * @param {string} name
 * @returns {string}
 */
export function greet(name) {
  return "hello " + name;
}

/**
 * @param {number} x
 * @returns {string}
 */
export function classify(x) {
  if (x > 0) {
    return "positive";
  }
  if (x < 0) {
    return "negative";
  }
  return "zero";
}
