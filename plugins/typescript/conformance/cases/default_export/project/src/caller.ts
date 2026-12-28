import Bar from "./shape";

export class Sub extends Bar {}

export function run(): number {
  return new Bar().area();
}
