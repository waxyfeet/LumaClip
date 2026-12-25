// Getting a clip ready costs the disk and the processor something, so it is done for one
// clip at a time, and only while somebody still wants it.

export class Preparing {
  private last: Promise<void> = Promise.resolve();

  /**
   * Calls `begin` when its turn has come. It gives back how to end what it began, and calls
   * `over` when that is done: then the next one's turn has come. Gives back what to call
   * when it is not wanted any more, which also makes room for the next one.
   */
  turn(begin: (over: () => void) => () => void): () => void {
    let isWanted = true;
    let end = () => {};
    let over = () => {};
    const done = new Promise<void>((tell) => (over = tell));
    this.last = this.last.then(() => {
      if (isWanted) end = begin(over);
      return done;
    });
    return () => {
      isWanted = false;
      end();
      over();
    };
  }
}
