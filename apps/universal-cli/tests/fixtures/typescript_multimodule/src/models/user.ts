import type { Order } from "./order";

export interface User {
  id: string;
  name: string;
  orders: Order[];
}

export enum Role {
  Admin,
  Member,
}

export function displayName(user: User): string {
  return user.name;
}
