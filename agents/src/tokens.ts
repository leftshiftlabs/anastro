// Thread tokens (§17.4, §18.4), minted by apid for threads this sidecar
// drives, cached until shortly before they expire.

type Minted = { token: string; expires_at: string };

export class ThreadTokens {
  private readonly cache = new Map<string, { token: string; refreshAt: number }>();
  private readonly pending = new Map<string, Promise<string>>();

  constructor(private readonly mint: (thread: string) => Promise<Response>) {}

  async get(thread: string, fresh = false): Promise<string> {
    const cached = this.cache.get(thread);
    if (!fresh && cached !== undefined && Date.now() < cached.refreshAt) return cached.token;
    let p = this.pending.get(thread);
    if (p === undefined) {
      p = this.fetch(thread).finally(() => this.pending.delete(thread));
      this.pending.set(thread, p);
    }
    return p;
  }

  private async fetch(thread: string): Promise<string> {
    const res = await this.mint(thread);
    if (!res.ok) throw new Error(`minting a token for thread ${thread}: ${res.status} ${await res.text()}`);
    const minted = (await res.json()) as Minted;
    const expires = Date.parse(minted.expires_at);
    // Renew at two thirds of its life.
    const refreshAt = Date.now() + Math.max(0, (expires - Date.now()) * (2 / 3));
    this.cache.set(thread, { token: minted.token, refreshAt });
    return minted.token;
  }
}
