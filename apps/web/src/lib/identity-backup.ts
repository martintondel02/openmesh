/**
 * v1.0 identity backup/restore client.
 *
 * The bridge owns the identity seed. These calls export a passphrase-encrypted `OMBK1` envelope
 * and restore one deliberately; neither the seed nor the passphrase is ever put in a URL, the
 * Zustand store, a toast, `console` output or web storage. The passphrase lives only in the
 * caller's function scope for the duration of the request. Contract:
 * docs/design/identity-backup.md and GET /api/openapi.json.
 */

export interface BridgeConnectionSettings {
  bridgeUrl: string;
  token: string;
}

export interface IdentityBackupKdf {
  name: 'argon2id';
  m_cost: number;
  t_cost: number;
  p_cost: number;
  /** Base64 of the 16-byte Argon2 salt (non-secret). */
  salt: string;
}

export interface IdentityBackupResult {
  format: 'OMBK1';
  /** Base64 `OMBK1` envelope; encrypted, but still sensitive. Never persist in web state. */
  backup: string;
  node_id: string;
  created_ms: number;
  kdf: IdentityBackupKdf;
}

export interface IdentityRestoreResult {
  ok: true;
  /** Node id that becomes active after the bridge restarts. */
  node_id: string;
  restart_required: true;
}

export interface IdentityBackupOptions {
  passphrase: string;
  label?: string;
  signal?: AbortSignal;
  fetchImpl?: typeof fetch;
}

export interface IdentityRestoreOptions {
  passphrase: string;
  /** Base64 `OMBK1` envelope read from a `.ombk` file. */
  backup: string;
  signal?: AbortSignal;
  fetchImpl?: typeof fetch;
}

export class IdentityBackupError extends Error {
  readonly status: number;
  readonly code: string | null;

  constructor(message: string, status = 0, code: string | null = null) {
    super(message);
    this.name = 'IdentityBackupError';
    this.status = status;
    this.code = code;
  }
}

interface BridgeErrorBody {
  error?: string;
  code?: string;
  message?: string;
}

/** Client-safe copy for every documented error code; never echoes request values. */
const ERROR_COPY: Record<string, string> = {
  unauthorized: 'The bridge rejected the token. Check the bearer token in Settings, then try again.',
  confirmation_required: 'Confirm the action first — exporting and restoring are deliberate steps.',
  bad_passphrase: 'Use a passphrase of at least 8 characters (and at most 256 bytes).',
  invalid_backup: 'That file is not a valid OpenMesh identity backup. Nothing was changed.',
  wrong_passphrase_or_tampered:
    'Wrong passphrase, or the file is damaged. Nothing was changed. Check the file and passphrase, then try again.',
  unsupported_version:
    'This backup was made by a newer OpenMesh version. Update the bridge, then try again. Nothing was changed.',
  unsupported_kdf: 'This backup uses a method this bridge does not support. Nothing was changed.',
  identity_mismatch: 'The backup does not match its own node id. Nothing was changed.',
  too_large: 'That file is too large to be an OpenMesh identity backup.',
  rate_limited: 'Too many identity-backup attempts. Wait a minute, then try again.',
  internal: 'The bridge could not process the identity backup. Nothing was changed; try again.',
  timeout: 'The bridge took too long. Check that it is running, then try again.',
  network: 'Could not reach the bridge. Check the connection, then try again.',
  invalid_response: 'The bridge returned an unexpected identity-backup response.',
};

/** Map a typed failure to the exact beginner-facing UI copy. */
export function describeIdentityBackupError(error: unknown): string {
  if (error instanceof IdentityBackupError) {
    return error.code ? (ERROR_COPY[error.code] ?? error.message) : error.message;
  }
  if (error instanceof Error) return error.message;
  return 'The identity backup request failed.';
}

/** Map a typed failure to the toast tone. */
export function identityBackupErrorTone(error: unknown): 'error' | 'warn' {
  return error instanceof IdentityBackupError && error.code === 'rate_limited' ? 'warn' : 'error';
}

function joinUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/$/, '')}/${path.replace(/^\//, '')}`;
}

async function postIdentity<T>(
  settings: BridgeConnectionSettings,
  path: string,
  body: unknown,
  options: { signal?: AbortSignal; fetchImpl?: typeof fetch; timeoutMs?: number },
): Promise<T> {
  const fetchImpl = options.fetchImpl ?? fetch;
  const controller = options.signal ? null : new AbortController();
  const timer = controller ? setTimeout(() => controller.abort(), options.timeoutMs ?? 30_000) : null;
  try {
    const response = await fetchImpl(joinUrl(settings.bridgeUrl, path), {
      method: 'POST',
      signal: options.signal ?? controller?.signal,
      headers: {
        Accept: 'application/json',
        'Content-Type': 'application/json',
        'X-OpenMesh-Client': 'web',
        ...(settings.token ? { Authorization: `Bearer ${settings.token}` } : {}),
      },
      body: JSON.stringify(body),
    });
    const payload = (await response.json().catch(() => null)) as unknown;
    if (!response.ok) {
      const record = payload && typeof payload === 'object' ? (payload as BridgeErrorBody) : {};
      const code = record.error ?? record.code ?? null;
      const fallback =
        response.status === 401
          ? ERROR_COPY.unauthorized
          : `The bridge rejected the identity backup (HTTP ${response.status}).`;
      throw new IdentityBackupError(
        (code && ERROR_COPY[code]) || record.message || fallback,
        response.status,
        code,
      );
    }
    return payload as T;
  } catch (cause) {
    if (cause instanceof IdentityBackupError) throw cause;
    if (cause instanceof DOMException && cause.name === 'AbortError') {
      throw new IdentityBackupError(ERROR_COPY.timeout!, 0, 'timeout');
    }
    throw new IdentityBackupError(
      ERROR_COPY.network!,
      0,
      'network',
    );
  } finally {
    if (timer) clearTimeout(timer);
  }
}

function isNodeId(value: unknown): value is string {
  return typeof value === 'string' && /^[0-9a-f]{16}$/.test(value);
}

/** `POST /api/identity/backup`: returns the encrypted envelope; the seed is never in the response. */
export async function exportIdentityBackup(
  settings: BridgeConnectionSettings,
  options: IdentityBackupOptions,
): Promise<IdentityBackupResult> {
  const body = {
    confirm: true,
    passphrase: options.passphrase,
    ...(options.label ? { label: options.label } : {}),
  };
  const payload = await postIdentity<IdentityBackupResult>(
    settings,
    '/api/identity/backup',
    body,
    options,
  );
  if (
    !payload ||
    payload.format !== 'OMBK1' ||
    typeof payload.backup !== 'string' ||
    !isNodeId(payload.node_id) ||
    typeof payload.created_ms !== 'number' ||
    payload.kdf?.name !== 'argon2id'
  ) {
    throw new IdentityBackupError(ERROR_COPY.invalid_response!, 0, 'invalid_response');
  }
  return payload;
}

/** `POST /api/identity/restore`: writes the seed and returns `restart_required`. */
export async function restoreIdentityBackup(
  settings: BridgeConnectionSettings,
  options: IdentityRestoreOptions,
): Promise<IdentityRestoreResult> {
  const payload = await postIdentity<IdentityRestoreResult>(
    settings,
    '/api/identity/restore',
    { confirm: true, passphrase: options.passphrase, backup: options.backup },
    options,
  );
  if (!payload || payload.ok !== true || !isNodeId(payload.node_id) || payload.restart_required !== true) {
    throw new IdentityBackupError(ERROR_COPY.invalid_response!, 0, 'invalid_response');
  }
  return payload;
}

/** Deterministic, filesystem-safe `.ombk` name. */
export function backupFileName(nodeId: string, createdMs: number): string {
  const safeNode = isNodeId(nodeId) ? nodeId : 'identity';
  const stamp = new Date(createdMs).toISOString().replace(/[:.]/g, '-');
  return `openmesh-identity-${safeNode}-${stamp}.ombk`;
}

/** Decode a base64 envelope to bytes without trusting it: the first bytes must be `OMBK1`. */
export function decodeBackupEnvelope(backup: string): Uint8Array {
  let binary: string;
  try {
    binary = atob(backup.trim());
  } catch {
    throw new IdentityBackupError(ERROR_COPY.invalid_backup!, 0, 'invalid_backup');
  }
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  if (bytes.length < 9 || String.fromCharCode(...bytes.subarray(0, 5)) !== 'OMBK1') {
    throw new IdentityBackupError(ERROR_COPY.invalid_backup!, 0, 'invalid_backup');
  }
  return bytes;
}

/** Encode bytes read from a `.ombk` file for the restore request body. */
export function encodeBackupFile(bytes: Uint8Array): string {
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

export interface BackupDownload {
  filename: string;
  blob: Blob;
  bytes: Uint8Array;
}

/** Build the download artifact without touching the DOM (testable). */
export function buildBackupDownload(result: IdentityBackupResult): BackupDownload {
  const bytes = decodeBackupEnvelope(result.backup);
  return {
    filename: backupFileName(result.node_id, result.created_ms),
    blob: new Blob([bytes.buffer as ArrayBuffer], { type: 'application/octet-stream' }),
    bytes,
  };
}

export interface DownloadDependencies {
  createObjectURL?: (blob: Blob) => string;
  revokeObjectURL?: (url: string) => void;
  click?: (filename: string, url: string) => void;
}

/**
 * Trigger the browser download for an exported envelope. The passphrase is not involved and the
 * backup is never written to web storage; the object URL is revoked immediately after the click.
 */
export function downloadIdentityBackup(
  result: IdentityBackupResult,
  dependencies: DownloadDependencies = {},
): BackupDownload {
  const download = buildBackupDownload(result);
  const createObjectURL = dependencies.createObjectURL ?? ((blob: Blob) => URL.createObjectURL(blob));
  const revokeObjectURL = dependencies.revokeObjectURL ?? ((url: string) => URL.revokeObjectURL(url));
  const click =
    dependencies.click ??
    ((filename: string, url: string) => {
      const anchor = document.createElement('a');
      anchor.href = url;
      anchor.download = filename;
      anchor.rel = 'noopener';
      document.body.appendChild(anchor);
      anchor.click();
      anchor.remove();
    });
  const url = createObjectURL(download.blob);
  try {
    click(download.filename, url);
  } finally {
    revokeObjectURL(url);
  }
  return download;
}
