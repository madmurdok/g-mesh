export function parse(input: string): string[];
export function parse(input: number, radix?: number): number;
export function parse(input: string | number, radix?: number): unknown {
  return typeof input === "string" ? [input] : Number(input);
}
