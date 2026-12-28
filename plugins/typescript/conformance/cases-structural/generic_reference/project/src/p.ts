export interface Widget {}
export interface T { tag: string }

export class Box<T> {
  get(): T {
    return null!;
  }
}

export class WidgetBox extends Box<Widget> {}

export const plain: Box = null!;
export const held: Box<Widget> = null!;

export class Holder<T> {
  item: T;
  wrap<T>(value: T): T {
    return value;
  }
}

export const real: T = { tag: "" };
