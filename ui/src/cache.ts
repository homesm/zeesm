import type {Json} from './api';
export const cacheBytes = (value: unknown, key = '') => (JSON.stringify(value).length + key.length) * 3 + 64;
export type Budget = {used: number; limit: number};

// Charge a conservative UTF-8 serialization bound plus per-record bookkeeping.
// This is a data budget, not a measurement of a browser engine's heap layout.
export class BoundedMap extends Map<string, Json> {
  private charges = new Map<string, number>();
  constructor(private budget: Budget) { super(); }
  override set(key: string, value: Json): this {
    const size = cacheBytes(value, key), previous = this.charges.get(key) || 0;
    if (this.budget.used - previous + size > this.budget.limit) throw Error('This view exceeds the browser data budget. Open a smaller view.');
    this.budget.used += size - previous; this.charges.set(key, size);
    return super.set(key, value);
  }
  override delete(key: string): boolean {
    this.budget.used -= this.charges.get(key) || 0; this.charges.delete(key);
    return super.delete(key);
  }
  override clear() { for (const key of this.keys()) this.delete(key); }
}
