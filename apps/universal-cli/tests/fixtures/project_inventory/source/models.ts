export interface User {
  id: number;
  name: string;
}

export function describe(user: User): string {
  return user.name;
}
