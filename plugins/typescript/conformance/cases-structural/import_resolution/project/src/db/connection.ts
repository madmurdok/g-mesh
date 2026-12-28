import { POOL_SIZE } from "./pool.js";
import { missing } from "./deleted.js";

export function connect(): number {
  return POOL_SIZE;
}
