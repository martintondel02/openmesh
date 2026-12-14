/**
 * Minimal canonical-CBOR reader for OMPage v1 documents (pages.md §4.4).
 *
 * The wire form is canonical CBOR: definite lengths, integers only, no tags, no
 * floats, text map keys. This reader accepts exactly that subset (plus booleans and
 * null, which unknown key values may carry), rejects indefinite items/tags/floats
 * and enforces small depth/byte/item budgets so a hostile block cannot exhaust the
 * renderer. It deliberately does not require canonical map-key ordering: readers must
 * ignore unknown keys inside a known format version, and ordering is a packer check.
 *
 * This is not a general CBOR library and intentionally has no dependency.
 */

/** Hard cap on a transported page block the browser will try to decode. */
export const MAX_PAGE_BLOCK_BYTES = 64 * 1024;

const MAX_DEPTH = 16;
const MAX_ITEMS = 512;

export class CborError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'CborError';
  }
}

export function decodeCbor(input: Uint8Array): unknown {
  if (input.length > MAX_PAGE_BLOCK_BYTES) {
    throw new CborError(`block is too large to decode (${input.length} bytes)`);
  }
  const reader = new CborReader(input);
  const value = reader.readValue(0);
  if (!reader.atEnd()) throw new CborError('trailing bytes after the CBOR value');
  return value;
}

class CborReader {
  private offset = 0;
  private items = 0;

  constructor(private readonly bytes: Uint8Array) {}

  atEnd(): boolean {
    return this.offset >= this.bytes.length;
  }

  private need(count: number): void {
    if (this.offset + count > this.bytes.length) throw new CborError('unexpected end of block');
  }

  private readByte(): number {
    this.need(1);
    return this.bytes[this.offset++]!;
  }

  private readArgument(additional: number): number | bigint {
    if (additional < 24) return additional;
    if (additional === 24) return this.readByte();
    if (additional === 25) {
      this.need(2);
      const value = (this.bytes[this.offset]! << 8) | this.bytes[this.offset + 1]!;
      this.offset += 2;
      return value;
    }
    if (additional === 26) {
      this.need(4);
      const view = new DataView(this.bytes.buffer, this.bytes.byteOffset + this.offset, 4);
      const value = view.getUint32(0);
      this.offset += 4;
      return value;
    }
    if (additional === 27) {
      this.need(8);
      const view = new DataView(this.bytes.buffer, this.bytes.byteOffset + this.offset, 8);
      const value = view.getBigUint64(0);
      this.offset += 8;
      return value;
    }
    if (additional === 31) throw new CborError('indefinite-length CBOR is not canonical');
    throw new CborError(`reserved CBOR additional information ${additional}`);
  }

  private countArgument(additional: number): number {
    const arg = this.readArgument(additional);
    if (typeof arg === 'bigint' || arg > this.bytes.length) {
      throw new CborError('CBOR length is out of range');
    }
    return arg;
  }

  readValue(depth: number): unknown {
    this.items += 1;
    if (this.items > MAX_ITEMS) throw new CborError('CBOR item budget exceeded');
    if (depth > MAX_DEPTH) throw new CborError('CBOR nesting is too deep');

    const initial = this.readByte();
    const major = initial >> 5;
    const additional = initial & 0x1f;

    switch (major) {
      case 0: {
        const value = this.readArgument(additional);
        if (typeof value === 'bigint') throw new CborError('integer exceeds the safe range');
        return value;
      }
      case 1: {
        const value = this.readArgument(additional);
        if (typeof value === 'bigint') throw new CborError('integer exceeds the safe range');
        return -1 - value;
      }
      case 2: {
        const length = this.countArgument(additional);
        this.need(length);
        const value = this.bytes.slice(this.offset, this.offset + length);
        this.offset += length;
        return value;
      }
      case 3: {
        const length = this.countArgument(additional);
        this.need(length);
        const slice = this.bytes.subarray(this.offset, this.offset + length);
        this.offset += length;
        try {
          return new TextDecoder('utf-8', { fatal: true }).decode(slice);
        } catch {
          throw new CborError('text is not valid UTF-8');
        }
      }
      case 4: {
        const length = this.countArgument(additional);
        if (length > MAX_ITEMS) throw new CborError('CBOR array budget exceeded');
        const value: unknown[] = [];
        for (let index = 0; index < length; index += 1) value.push(this.readValue(depth + 1));
        return value;
      }
      case 5: {
        const length = this.countArgument(additional);
        if (length > MAX_ITEMS) throw new CborError('CBOR map budget exceeded');
        const value: Record<string, unknown> = Object.create(null) as Record<string, unknown>;
        for (let index = 0; index < length; index += 1) {
          const key = this.readValue(depth + 1);
          if (typeof key !== 'string') throw new CborError('CBOR map keys must be text');
          if (Object.prototype.hasOwnProperty.call(value, key)) {
            throw new CborError(`duplicate CBOR map key "${key}"`);
          }
          value[key] = this.readValue(depth + 1);
        }
        return value;
      }
      case 6:
        throw new CborError('CBOR tags are not allowed in canonical page blocks');
      case 7: {
        if (additional === 20) return false;
        if (additional === 21) return true;
        if (additional === 22) return null;
        if (additional === 25 || additional === 26 || additional === 27) {
          throw new CborError('floating-point values are not allowed in canonical page blocks');
        }
        throw new CborError(`unsupported CBOR simple value ${additional}`);
      }
      default:
        throw new CborError(`unsupported CBOR major type ${major}`);
    }
  }
}

/** Decode a standard base64 string (bridge page bodies) into bytes. */
export function base64ToBytes(value: string): Uint8Array {
  const clean = value.replace(/\s+/g, '');
  if (!/^[A-Za-z0-9+/]*={0,2}$/.test(clean)) throw new CborError('page body is not valid base64');
  let binary: string;
  try {
    binary = atob(clean);
  } catch {
    throw new CborError('page body is not valid base64');
  }
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return bytes;
}
