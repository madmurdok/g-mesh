import * as ns from "./mod";
import * as barrel from "./barrel";

export function callsDirectly(): number {
  return ns.someExport();
}

export function callsThroughBarrel(): number {
  return barrel.aliased();
}
