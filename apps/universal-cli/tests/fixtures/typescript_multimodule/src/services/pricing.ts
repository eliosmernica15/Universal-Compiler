import type { Order } from "../models/order";

export function totalOf(orders: Order[]): number {
  let total: number = 0;
  for (const order of orders) {
    total = total + order.total;
  }
  return total;
}

export function classify(total: number): string {
  if (total > 0) {
    return "positive";
  }
  return "other";
}
