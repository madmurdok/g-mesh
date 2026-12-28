import { parse } from "./lib";

export function useString(): string[] {
  return parse("x") as string[];
}

export function useNumber(): number {
  return parse(10, 16);
}
