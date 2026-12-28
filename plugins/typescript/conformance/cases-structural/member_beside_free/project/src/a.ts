
export class S {
  x = 1;
  getX(): number { return this.x + x(); }
}
export function x(): number { return 0; }
export class T {
  y(): number { return 1; }
  callY(): number { return this.y() + y(); }
}
export function y(): number { return 2; }
export function local(): number { return x() + y(); }
