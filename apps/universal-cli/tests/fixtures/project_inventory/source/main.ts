import { User, describe } from "./models";

export function greeting(user: User): string {
  return "hello " + describe(user);
}
