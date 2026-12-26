/**
 * A generic overload set with two signatures over one implementation,
 * imported from another file: the native server answers a call to it with
 * every signature, so the call's own signature is told apart by the plugin.
 */
export function wrap<T>(items: T[]): T[];
export function wrap<T>(item: T): T[];
export function wrap<T>(value: T | T[]): T[] {
  return Array.isArray(value) ? value : [value];
}
