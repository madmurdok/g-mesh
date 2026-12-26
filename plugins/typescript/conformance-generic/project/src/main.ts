import { wrap } from "./overload";

// One call under each of `wrap`'s two signatures: two CALLS edges onto the one
// merged declaration, told apart by `toDeclaration`.
export function useWrap(): number {
  return wrap([1, 2]).length + wrap("a").length;
}
