/**
 * Bounded browser cache for OMPage image assets (docs/design/pages.md §4.6/§8).
 *
 * Images are only fetched after an explicit user action and only from the bridge's per-block
 * route. The bridge verifies the signed manifest and block hashes before it serves them; this
 * module keeps a second, display-only size/hash guard and stores the exact bytes as a local
 * `data:` URL so a page never points at a remote URL.
 *
 * The cache is bounded by the same device budgets as the page cache and evicts by LRU. Private
 * sites stay in memory for the session and are never written to `localStorage`.
 */

import type { PageLoadedImage } from '../../types/pages';
import { PAGES_CACHE_MAX_SITE_BYTES, PAGES_CACHE_MAX_TOTAL_BYTES } from './cache';
import type { PageCacheStorage } from './cache';
import { MAX_PAGE_BLOCK_BYTES } from './cbor';

export const PAGES_IMAGE_CACHE_STORAGE_KEY = 'openmesh.pages.images.v1';
export const PAGES_IMAGE_CACHE_MAX_BYTES = PAGES_CACHE_MAX_TOTAL_BYTES;
export const PAGES_IMAGE_CACHE_MAX_SITE_BYTES = PAGES_CACHE_MAX_SITE_BYTES;
export const MAX_PAGE_IMAGE_BYTES = MAX_PAGE_BLOCK_BYTES;
export const PAGE_IMAGE_MIMES = ['image/png', 'image/jpeg', 'image/webp', 'image/avif'] as const;

export type PageImageCacheStatus = 'saved' | 'session-only' | 'quota';

export interface CachedPageImage {
  site: string;
  block: string;
  mime: string;
  /** Decoded image payload bytes. */
  size: number;
  /** Local data URL built from the verified bytes. */
  dataUrl: string;
  lastUsedMs: number;
}

export interface PageImageCacheOptions {
  storage?: PageCacheStorage | null;
  now?: () => number;
  namespace?: string;
  maxBytes?: number;
  maxSiteBytes?: number;
}

export interface PageImageCacheReport {
  entries: number;
  bytes: number;
  maxBytes: number;
  privateEntries: number;
  persistent: boolean;
}

export function isPageImageMime(mime: string): boolean {
  return (PAGE_IMAGE_MIMES as readonly string[]).includes(mime.toLowerCase());
}

export function bytesToDataUrl(mime: string, bytes: Uint8Array): string {
  let binary = '';
  const chunk = 0x8000;
  for (let offset = 0; offset < bytes.length; offset += chunk) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk));
  }
  return `data:${mime};base64,${btoa(binary)}`;
}

/** SHA-256 as lowercase hex, or `null` when the runtime has no WebCrypto (display guard only). */
export async function sha256Hex(bytes: Uint8Array): Promise<string | null> {
  const subtle = globalThis.crypto?.subtle;
  if (!subtle) return null;
  try {
    const digest = await subtle.digest('SHA-256', bytes as unknown as BufferSource);
    return [...new Uint8Array(digest)].map((byte) => byte.toString(16).padStart(2, '0')).join('');
  } catch {
    return null;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function key(site: string, block: string): string {
  return `${site}/${block}`;
}

function isHex64(value: string): boolean {
  return /^[0-9a-f]{64}$/.test(value);
}

function sanitize(raw: unknown): CachedPageImage | null {
  if (!isRecord(raw)) return null;
  const site = typeof raw.site === 'string' ? raw.site : '';
  const block = typeof raw.block === 'string' ? raw.block : '';
  const mime = typeof raw.mime === 'string' ? raw.mime.toLowerCase() : '';
  if (!isHex64(site) || !isHex64(block) || !isPageImageMime(mime)) return null;
  if (typeof raw.dataUrl !== 'string' || !raw.dataUrl.startsWith(`data:${mime};base64,`)) return null;
  if (typeof raw.size !== 'number' || !Number.isFinite(raw.size) || raw.size < 0) return null;
  return {
    site,
    block,
    mime,
    size: raw.size,
    dataUrl: raw.dataUrl,
    lastUsedMs:
      typeof raw.lastUsedMs === 'number' && Number.isFinite(raw.lastUsedMs) ? raw.lastUsedMs : 0,
  };
}

/** Stored bytes: the data URL is what `localStorage` holds, so account for its string length. */
function storedBytes(image: CachedPageImage): number {
  return image.dataUrl.length;
}

export class PagesImageCache {
  private readonly storage: PageCacheStorage | null;
  private readonly now: () => number;
  private readonly namespace: string;
  private readonly maxBytes: number;
  private readonly maxSiteBytes: number;
  private images = new Map<string, CachedPageImage>();
  private privateImages = new Map<string, CachedPageImage>();

  constructor(options: PageImageCacheOptions = {}) {
    this.storage = options.storage !== undefined ? options.storage : defaultStorage();
    this.now = options.now ?? (() => Date.now());
    this.namespace = options.namespace ?? PAGES_IMAGE_CACHE_STORAGE_KEY;
    this.maxBytes = options.maxBytes ?? PAGES_IMAGE_CACHE_MAX_BYTES;
    this.maxSiteBytes = options.maxSiteBytes ?? PAGES_IMAGE_CACHE_MAX_SITE_BYTES;
    this.load();
  }

  get isPersistent(): boolean {
    return this.storage !== null;
  }

  private load(): void {
    if (!this.storage) return;
    try {
      const raw = this.storage.getItem(this.namespace);
      if (!raw) return;
      const parsed = JSON.parse(raw) as unknown;
      if (!isRecord(parsed) || parsed.v !== 1 || !isRecord(parsed.images)) return;
      for (const value of Object.values(parsed.images)) {
        const image = sanitize(value);
        if (image) this.images.set(key(image.site, image.block), image);
      }
      this.evict();
    } catch {
      // A corrupt cache is dropped; the next explicit load fetches again.
    }
  }

  private flush(): void {
    if (!this.storage) return;
    const images: Record<string, CachedPageImage> = {};
    for (const [imageKey, image] of this.images) images[imageKey] = image;
    try {
      this.storage.setItem(this.namespace, JSON.stringify({ v: 1, images }));
    } catch {
      // Quota exhausted: drop the oldest half and retry once, then keep memory only.
      const ordered = [...this.images.values()].sort((a, b) => a.lastUsedMs - b.lastUsedMs);
      for (const image of ordered.slice(0, Math.ceil(ordered.length / 2))) {
        this.images.delete(key(image.site, image.block));
      }
      try {
        const retry: Record<string, CachedPageImage> = {};
        for (const [imageKey, image] of this.images) retry[imageKey] = image;
        this.storage.setItem(this.namespace, JSON.stringify({ v: 1, images: retry }));
      } catch {
        // Storage blocked; the in-memory copy still serves this session.
      }
    }
  }

  get(site: string, block: string): CachedPageImage | null {
    const imageKey = key(site, block);
    const image = this.privateImages.get(imageKey) ?? this.images.get(imageKey) ?? null;
    if (!image) return null;
    image.lastUsedMs = this.now();
    if (!this.privateImages.has(imageKey)) this.flush();
    return image;
  }

  put(
    site: string,
    block: string,
    mime: string,
    size: number,
    dataUrl: string,
    isPrivate: boolean,
  ): PageImageCacheStatus {
    const image: CachedPageImage = {
      site,
      block,
      mime: mime.toLowerCase(),
      size,
      dataUrl,
      lastUsedMs: this.now(),
    };
    if (storedBytes(image) > this.maxSiteBytes) return 'quota';
    if (isPrivate) {
      this.privateImages.set(key(site, block), image);
      this.images.delete(key(site, block));
      this.evict();
      return 'session-only';
    }
    this.images.set(key(site, block), image);
    this.privateImages.delete(key(site, block));
    this.evict();
    this.flush();
    return this.isPersistent ? 'saved' : 'session-only';
  }

  /** Assemble the repository-facing result from a cache hit. */
  toLoadedImage(image: CachedPageImage): PageLoadedImage {
    return {
      site: image.site,
      block: image.block,
      mime: image.mime,
      size: image.size,
      dataUrl: image.dataUrl,
      fromCache: true,
      hashChecked: false,
    };
  }

  report(): PageImageCacheReport {
    const all = [...this.images.values(), ...this.privateImages.values()];
    return {
      entries: all.length,
      bytes: all.reduce((total, image) => total + storedBytes(image), 0),
      maxBytes: this.maxBytes,
      privateEntries: this.privateImages.size,
      persistent: this.isPersistent,
    };
  }

  clear(): void {
    this.images.clear();
    this.privateImages.clear();
    try {
      this.storage?.removeItem(this.namespace);
    } catch {
      // Ignore a blocked storage backend.
    }
  }

  private evict(): void {
    const all = [...this.images.values(), ...this.privateImages.values()];
    const bySite = new Map<string, CachedPageImage[]>();
    for (const image of all) {
      const list = bySite.get(image.site) ?? [];
      list.push(image);
      bySite.set(image.site, list);
    }
    for (const [site, images] of bySite) {
      images.sort((left, right) => left.lastUsedMs - right.lastUsedMs);
      let total = images.reduce((sum, image) => sum + storedBytes(image), 0);
      while (total > this.maxSiteBytes && images.length > 0) {
        const victim = images.shift();
        if (!victim) break;
        total -= storedBytes(victim);
        this.remove(victim);
      }
      void site;
    }
    const ordered = [...this.images.values(), ...this.privateImages.values()].sort(
      (left, right) => left.lastUsedMs - right.lastUsedMs,
    );
    let total = ordered.reduce((sum, image) => sum + storedBytes(image), 0);
    for (const victim of ordered) {
      if (total <= this.maxBytes) break;
      total -= storedBytes(victim);
      this.remove(victim);
    }
  }

  private remove(image: CachedPageImage): void {
    const imageKey = key(image.site, image.block);
    if (this.privateImages.has(imageKey)) this.privateImages.delete(imageKey);
    else this.images.delete(imageKey);
  }
}

function defaultStorage(): PageCacheStorage | null {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return null;
    return window.localStorage;
  } catch {
    return null;
  }
}
