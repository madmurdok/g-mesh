import * as ns from "./mod";
import { someExport } from "./mod";

export function callsThroughNamespace(): number {
  return ns.someExport();
}

export function callsByName(): number {
  return someExport();
}
