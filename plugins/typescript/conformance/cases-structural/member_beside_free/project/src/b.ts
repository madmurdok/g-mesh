
import { x, y, T } from "./a";
import * as a from "./a";
export function useFree(): number { return x() + y() + a.x() + a.y(); }
export function useMembers(t: T): number { return t.y(); }
