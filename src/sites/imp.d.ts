// Imprint SDK: injected as window.imp on published HTML. No import needed.
export {};

type ImpJson = null | boolean | number | string | ImpJson[] | { [key: string]: ImpJson };

interface ImpProfile {
  readonly displayName: string;
  readonly username: string;
  /** Small PNG data URL, or null. Does not contain the Discord account ID. */
  readonly avatarUrl: string | null;
}

interface ImpSDK {
  /** Site-specific player ID. Null without a player grant. Not a Discord ID. */
  readonly me: string | null;
  /** Signed-in Activity profile; initially null. Listen for the imp:profile event. */
  readonly profile: ImpProfile | null;
  /** Returns the stored value, or null for a missing key. */
  get(key: string): Promise<ImpJson>;
  /** Upserts a value. Max 4096 UTF-8 JSON bytes and 64 keys per site. */
  set(key: string, value: ImpJson): Promise<true>;
  /** Returns an object mapping keys to values, or {} when empty. */
  list(): Promise<Record<string, ImpJson>>;
  /** Loads this signed-in player's progress for this site, or null. */
  loadProgress(): Promise<ImpJson>;
  /** Replaces this player's save (up to 4096 UTF-8 JSON bytes); null clears it. */
  saveProgress(value: ImpJson): Promise<true>;
}

// All state calls need a player grant and reject with Error on failure.
// Keys: 1–64 ASCII letters, digits, dots, underscores or hyphens; no leading dot.
// get/set/list are shared across signed-in players. Progress saves are per player,
// separate from those 64 shared keys, with up to 64 player saves per site. Don't store secrets.
declare global {
  const imp: ImpSDK;
  interface Window {
    readonly imp: ImpSDK;
  }
  interface WindowEventMap {
    /** Re-read window.imp.profile; the event carries no profile data. */
    "imp:profile": Event;
  }
}
