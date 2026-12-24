// Getting a clip ready costs the disk and the processor something, so it is done for one
// clip at a time, for each clip once, and only while somebody still wants it.

export class Preparing {
  private last: Promise<unknown> = Promise.resolve();
  private readonly ready = new Map<string, Promise<unknown>>();

  /**
   * What `make` gives, made at most once for this `key`. Null when nobody wanted it any
   * more when its turn came. What failed is tried again when it is asked for again.
   */
  get<T>(key: string, make: () => Promise<T>, stillWanted: () => boolean): Promise<T | null> {
    const known = this.ready.get(key);
    if (known) return known as Promise<T>;
    const turn = this.last.then(() => {
      if (!stillWanted()) return null;
      // Someone else may have asked for the same while this one waited.
      const now = this.ready.get(key) ?? make();
      this.ready.set(key, now);
      now.catch(() => this.ready.delete(key));
      return now as Promise<T>;
    });
    this.last = turn.catch(() => undefined);
    return turn;
  }
}
