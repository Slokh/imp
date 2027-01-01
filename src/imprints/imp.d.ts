// Imprint SDK: injected as window.imp on published HTML. No import needed.
export {};

type ImpJson = null | boolean | number | string | ImpJson[] | { [key: string]: ImpJson };

interface ImpProfile {
  readonly displayName: string;
  readonly username: string;
  /** Short, Imprint-local PNG URL, or null. Store the URL, not the image. */
  readonly avatarUrl: string | null;
}

interface ImpShareCard {
  /** Optional result or invitation (at most 100 characters). */
  headline?: string;
  /** Optional context (at most 400 characters). */
  detail?: string;
  /** Optional picture: a canvas as it looks now, or a published PNG, JPEG, or WebP up to 512 KiB with alt text. Defaults to the cover. */
  image?: HTMLCanvasElement | { path: string; alt: string };
  /** Open works for non-games; either label opens the same Activity. Defaults to Play. */
  action?: 'open' | 'play';
}

interface ImpNavigation {
  /** Two to four sections. IDs use lowercase letters, digits and hyphens, start with a letter, and are at most 24 characters. Labels are at most 14 characters. */
  tabs: ReadonlyArray<{ id: string; label: string }>;
  /** ID of the section the Imprint is showing. Defaults to the first tab. */
  active?: string;
  /** Render the selected section, then call navigation again with its ID as active. */
  onSelect(id: string): void;
}

interface ImpSDK {
  /** Player ID in this Imprint. Null without a player grant. Not a Discord ID. */
  readonly me: string | null;
  /** Signed-in Activity profile; initially null. Listen for the imp:profile event. */
  readonly profile: ImpProfile | null;
  /** Returns the stored value, or null for a missing key. */
  get(key: string): Promise<ImpJson>;
  /** Upserts a value; null removes the key. Max 4096 UTF-8 JSON bytes and 64 keys per Imprint. */
  set(key: string, value: ImpJson): Promise<true>;
  /** Returns an object mapping keys to values, or {} when empty. */
  list(): Promise<Record<string, ImpJson>>;
  /** Loads this signed-in player's progress for this Imprint, or null. */
  loadProgress(): Promise<ImpJson>;
  /** Replaces this player's save (up to 4096 UTF-8 JSON bytes); null clears it. */
  saveProgress(value: ImpJson): Promise<true>;
  /** Say what's going on in this Imprint on its tile in the library, such as "Mika leads by 4". One line of up to 48 characters, shown with the player's face when known. null returns the tile to its title. */
  tile(text: string | null): Promise<true>;
  /** True in the Activity launcher, on Discord or the web. */
  readonly canNavigate: boolean;
  /** Configure the tabs, shown under a tall frame and beside a wide one, or pass null to remove them. Does nothing outside the Activity launcher. */
  navigation(options: ImpNavigation | null): void;
  /** True inside a signed-in Discord Activity, not in the standalone browser view. */
  readonly canShare: boolean;
  /** From a click/tap, preview an Imprint card and confirm to post to this Discord channel. Returns whether it was posted. */
  share(card?: ImpShareCard): Promise<boolean>;
}

// All state calls need a player grant and reject with Error on failure.
// Keys: 1–64 ASCII letters, digits, dots, underscores or hyphens; no leading dot.
// get/set/list are shared across signed-in players. Progress saves are per player,
// separate from those 64 shared keys, with up to 64 player saves per Imprint. Don't store secrets.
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
