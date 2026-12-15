import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  IdentityBackupError,
  backupFileName,
  buildBackupDownload,
  decodeBackupEnvelope,
  describeIdentityBackupError,
  downloadIdentityBackup,
  encodeBackupFile,
  exportIdentityBackup,
  identityBackupErrorTone,
  restoreIdentityBackup,
  type IdentityBackupResult,
} from '../identity-backup';

const SETTINGS = { bridgeUrl: 'http://127.0.0.1:8787', token: 'test-token' };
const PASS = 'correct horse battery staple';
const ENVELOPE = new Uint8Array([0x4f, 0x4d, 0x42, 0x4b, 0x31, 0, 0, 0, 0, 1, 2, 3]);
const BACKUP = btoa(String.fromCharCode(...ENVELOPE));

const RESULT: IdentityBackupResult = {
  format: 'OMBK1',
  backup: BACKUP,
  node_id: '68102c09d9c0aeca',
  created_ms: 1_767_500_000_000,
  kdf: { name: 'argon2id', m_cost: 19_456, t_cost: 2, p_cost: 1, salt: 'c2FsdA==' },
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('identity backup API client', () => {
  it('posts confirm+passphrase to the export route and parses the envelope metadata', async () => {
    const fetchMock = vi.fn(async () => jsonResponse(RESULT));
    vi.stubGlobal('fetch', fetchMock);

    const result = await exportIdentityBackup(SETTINGS, { passphrase: PASS, label: 'phone' });

    expect(result).toEqual(RESULT);
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toBe('http://127.0.0.1:8787/api/identity/backup');
    expect(init.method).toBe('POST');
    const headers = init.headers as Record<string, string>;
    expect(headers.Authorization).toBe('Bearer test-token');
    expect(headers['X-OpenMesh-Client']).toBe('web');
    expect(JSON.parse(String(init.body))).toEqual({ confirm: true, passphrase: PASS, label: 'phone' });
  });

  it('posts confirm+passphrase+backup to the restore route and parses 202', async () => {
    const fetchMock = vi.fn(async () =>
      jsonResponse({ ok: true, node_id: '71b2c3d4e5f60718', restart_required: true }, 202),
    );
    vi.stubGlobal('fetch', fetchMock);

    const result = await restoreIdentityBackup(SETTINGS, { passphrase: PASS, backup: BACKUP });

    expect(result).toEqual({ ok: true, node_id: '71b2c3d4e5f60718', restart_required: true });
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toBe('http://127.0.0.1:8787/api/identity/restore');
    expect(JSON.parse(String(init.body))).toEqual({ confirm: true, passphrase: PASS, backup: BACKUP });
  });

  it('maps wrong-passphrase/tamper 409 responses to typed UI copy without echoing the passphrase', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        jsonResponse(
          {
            error: 'wrong_passphrase_or_tampered',
            message: `bad: ${PASS}`,
            code: 'wrong_passphrase_or_tampered',
          },
          409,
        ),
      ),
    );
    const failure = await restoreIdentityBackup(SETTINGS, { passphrase: PASS, backup: BACKUP }).catch(
      (cause: unknown) => cause,
    );
    expect(failure).toBeInstanceOf(IdentityBackupError);
    expect(failure).toMatchObject({ status: 409, code: 'wrong_passphrase_or_tampered' });
    const copy = describeIdentityBackupError(failure);
    expect(copy).toContain('Wrong passphrase, or the file is damaged');
    expect(copy).not.toContain(PASS);
  });

  it('maps auth, rate-limit, size and malformed responses to stable codes', async () => {
    const cases: Array<[number, Record<string, unknown>]> = [
      [401, { error: 'unauthorized' }],
      [429, { error: 'rate_limited', message: 'Too many attempts' }],
      [413, { error: 'too_large' }],
      [400, { error: 'invalid_backup' }],
      [409, { error: 'unsupported_version' }],
    ];
    for (const [status, body] of cases) {
      vi.stubGlobal('fetch', vi.fn(async () => jsonResponse(body, status)));
      const failure = await exportIdentityBackup(SETTINGS, { passphrase: PASS }).catch(
        (cause: unknown) => cause,
      );
      expect(failure).toMatchObject({ status, code: body.error });
      expect(describeIdentityBackupError(failure)).not.toContain(PASS);
    }
    expect(identityBackupErrorTone(new IdentityBackupError('x', 429, 'rate_limited'))).toBe('warn');
    expect(identityBackupErrorTone(new IdentityBackupError('x', 409, 'wrong_passphrase_or_tampered'))).toBe('error');
  });

  it('rejects an unexpected successful response instead of trusting it', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => jsonResponse({ format: 'nope', backup: 'x' })));
    await expect(exportIdentityBackup(SETTINGS, { passphrase: PASS })).rejects.toMatchObject({
      code: 'invalid_response',
    });
    vi.stubGlobal('fetch', vi.fn(async () => jsonResponse({ ok: true, node_id: 'bad' }, 202)));
    await expect(restoreIdentityBackup(SETTINGS, { passphrase: PASS, backup: BACKUP })).rejects.toMatchObject({
      code: 'invalid_response',
    });
  });

  it('wraps network failures and never logs the passphrase', async () => {
    const log = vi.spyOn(console, 'log').mockImplementation(() => {});
    const errorLog = vi.spyOn(console, 'error').mockImplementation(() => {});
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        throw new Error('connection refused');
      }),
    );
    const failure = await exportIdentityBackup(SETTINGS, { passphrase: PASS }).catch(
      (cause: unknown) => cause,
    );
    expect(failure).toMatchObject({ status: 0, code: 'network' });
    expect((failure as Error).message).toContain('Could not reach the bridge');
    expect(log).not.toHaveBeenCalled();
    expect(errorLog).not.toHaveBeenCalled();
  });
});

describe('identity backup download/restore handlers', () => {
  it('builds a deterministic .ombk filename and binary blob from the envelope', () => {
    const download = buildBackupDownload(RESULT);
    expect(download.filename).toBe('openmesh-identity-68102c09d9c0aeca-2026-01-04T04-13-20-000Z.ombk');
    expect(download.bytes).toEqual(ENVELOPE);
    expect(download.blob.type).toBe('application/octet-stream');
    expect(download.blob.size).toBe(ENVELOPE.length);
    expect(backupFileName('not-a-node', 0)).toBe('openmesh-identity-identity-1970-01-01T00-00-00-000Z.ombk');
  });

  it('clicks a download once, then revokes the object URL', () => {
    const createObjectURL = vi.fn(() => 'blob:backup');
    const revokeObjectURL = vi.fn();
    const click = vi.fn();
    const download = downloadIdentityBackup(RESULT, { createObjectURL, revokeObjectURL, click });
    expect(createObjectURL).toHaveBeenCalledTimes(1);
    expect(click).toHaveBeenCalledWith(download.filename, 'blob:backup');
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:backup');
  });

  it('round-trips file bytes through base64 and rejects non-OMBK1 files', () => {
    expect(decodeBackupEnvelope(BACKUP)).toEqual(ENVELOPE);
    expect(encodeBackupFile(ENVELOPE)).toBe(BACKUP);
    expect(() => decodeBackupEnvelope(btoa('not-a-backup'))).toThrowError(/not a valid OpenMesh identity backup/);
    expect(() => decodeBackupEnvelope('%%%')).toThrowError(IdentityBackupError);
  });

  it('does not persist the passphrase or backup in web storage', async () => {
    const setItem = vi.fn();
    const getItem = vi.fn();
    vi.stubGlobal('localStorage', { setItem, getItem });
    vi.stubGlobal('fetch', vi.fn(async () => jsonResponse(RESULT)));
    await exportIdentityBackup(SETTINGS, { passphrase: PASS });
    expect(setItem).not.toHaveBeenCalled();
    expect(getItem).not.toHaveBeenCalled();
  });
});
