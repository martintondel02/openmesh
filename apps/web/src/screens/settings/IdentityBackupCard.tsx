import { useRef, useState } from 'react';
import {
  AlertTriangle,
  CheckCircle2,
  Download,
  Eye,
  EyeOff,
  FileUp,
  KeyRound,
  ShieldCheck,
  Upload,
} from 'lucide-react';
import type { Toast } from '../../store/app';
import type { TransportMode } from '../../types/api';
import { Badge, Button, SectionTitle } from '../../components/ui/primitives';
import { Callout, Field, TextInput } from '../../components/ui/forms';
import { HelpLink } from '../../components/ui/help';
import { cn, formatNodeId } from '../../lib/utils';
import {
  decodeBackupEnvelope,
  describeIdentityBackupError,
  downloadIdentityBackup,
  encodeBackupFile,
  exportIdentityBackup,
  restoreIdentityBackup,
  type IdentityBackupResult,
  type IdentityRestoreResult,
} from '../../lib/identity-backup';

export interface IdentityBackupCardProps {
  mode: TransportMode;
  bridgeUrl: string;
  token: string;
  nodeId: string | null;
  variant?: 'beginner' | 'advanced';
  /** Toast sink (Settings screen or Beginner settings). */
  onToast?: (toast: Omit<Toast, 'id'>) => void;
  /** Test seam; defaults to the browser download handler. */
  onDownload?: (result: IdentityBackupResult) => void;
}

function utf8Length(value: string): number {
  return new TextEncoder().encode(value).length;
}

function passphraseError(value: string): string | null {
  if (value.length === 0) return 'Enter a backup passphrase.';
  if (utf8Length(value) < 8) return 'Use at least 8 characters — a short phrase of several words is better.';
  if (utf8Length(value) > 256) return 'That passphrase is too long (maximum 256 bytes).';
  return null;
}

function formatCreated(createdMs: number): string {
  try {
    return new Date(createdMs).toLocaleString();
  } catch {
    return String(createdMs);
  }
}

/**
 * Identity backup card (v1.0): export a passphrase-encrypted `OMBK1` file, or restore one with a
 * typed confirmation. The seed never appears here and the passphrase stays in component state for
 * the request only; nothing is written to the store or web storage.
 */
export function IdentityBackupCard({
  mode,
  bridgeUrl,
  token,
  nodeId,
  variant = 'advanced',
  onToast,
  onDownload,
}: IdentityBackupCardProps) {
  const live = mode === 'live';
  const connected = live && Boolean(bridgeUrl.trim()) && Boolean(token.trim());

  const [exportPassphrase, setExportPassphrase] = useState('');
  const [exportConfirm, setExportConfirm] = useState('');
  const [showExport, setShowExport] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exportDone, setExportDone] = useState<IdentityBackupResult | null>(null);

  const [restoreFile, setRestoreFile] = useState<File | null>(null);
  const [restorePassphrase, setRestorePassphrase] = useState('');
  const [restoreConfirm, setRestoreConfirm] = useState('');
  const [showRestore, setShowRestore] = useState(false);
  const [restoring, setRestoring] = useState(false);
  const [restoreError, setRestoreError] = useState<string | null>(null);
  const [restoreDone, setRestoreDone] = useState<IdentityRestoreResult | null>(null);
  const fileInput = useRef<HTMLInputElement | null>(null);

  const exportPassError = exportPassphrase ? passphraseError(exportPassphrase) : null;
  const exportMismatch =
    exportConfirm.length > 0 && exportConfirm !== exportPassphrase ? 'The two passphrases do not match.' : null;
  const restorePassError = restorePassphrase ? passphraseError(restorePassphrase) : null;
  const confirmError =
    restoreConfirm.length > 0 && restoreConfirm !== 'RESTORE' ? 'Type RESTORE exactly (capital letters).' : null;

  const resetExportFields = () => {
    setExportPassphrase('');
    setExportConfirm('');
    setShowExport(false);
  };

  const resetRestoreFields = () => {
    setRestorePassphrase('');
    setRestoreConfirm('');
    setShowRestore(false);
    setRestoreFile(null);
    if (fileInput.current) fileInput.current.value = '';
  };

  const handleExport = async () => {
    setExportError(null);
    if (!connected) {
      setExportError('Connect to a live bridge and add its token in Settings first.');
      return;
    }
    const invalid = passphraseError(exportPassphrase);
    if (invalid) {
      setExportError(invalid);
      return;
    }
    if (exportPassphrase !== exportConfirm) {
      setExportError('The two passphrases do not match.');
      return;
    }
    setExporting(true);
    try {
      const result = await exportIdentityBackup(
        { bridgeUrl, token },
        { passphrase: exportPassphrase, label: 'web Settings export' },
      );
      // Build and trigger the download before clearing the passphrase: the envelope is ciphertext
      // and contains no plaintext seed.
      (onDownload ?? downloadIdentityBackup)(result);
      setExportDone(result);
      resetExportFields();
      onToast?.({
        kind: 'success',
        title: 'Encrypted identity backup downloaded',
        message: `Store the .ombk file offline. The passphrase is not saved anywhere; anyone with the file and passphrase owns this identity.`,
        helpTopic: 'security',
      });
    } catch (error) {
      setExportError(describeIdentityBackupError(error));
      onToast?.({
        kind: 'error',
        title: 'Backup failed',
        message: describeIdentityBackupError(error),
        helpTopic: 'security',
      });
    } finally {
      // Clear passphrase material from component state even on failure.
      setExportPassphrase('');
      setExportConfirm('');
      setExporting(false);
    }
  };

  const handleRestore = async () => {
    setRestoreError(null);
    if (!connected) {
      setRestoreError('Connect to a live bridge and add its token in Settings first.');
      return;
    }
    if (!restoreFile) {
      setRestoreError('Choose the .ombk backup file first.');
      return;
    }
    if (restoreFile.size > 4096) {
      setRestoreError('That file is too large to be an OpenMesh identity backup.');
      return;
    }
    const invalid = passphraseError(restorePassphrase);
    if (invalid) {
      setRestoreError(invalid);
      return;
    }
    if (restoreConfirm !== 'RESTORE') {
      setRestoreError('Type RESTORE exactly to confirm.');
      return;
    }
    setRestoring(true);
    try {
      const bytes = new Uint8Array(await restoreFile.arrayBuffer());
      // Validate locally first so a renamed random file never reaches the bridge.
      decodeBackupEnvelope(encodeBackupFile(bytes));
      const result = await restoreIdentityBackup(
        { bridgeUrl, token },
        { passphrase: restorePassphrase, backup: encodeBackupFile(bytes) },
      );
      setRestoreDone(result);
      resetRestoreFields();
      onToast?.({
        kind: 'warn',
        title: 'Backup verified and written — restart required',
        message: `The bridge still uses the current identity until it restarts. The restored node id is ${result.node_id}.`,
        helpTopic: 'security',
      });
    } catch (error) {
      setRestoreError(describeIdentityBackupError(error));
      onToast?.({
        kind: 'error',
        title: 'Restore failed',
        message: describeIdentityBackupError(error),
        helpTopic: 'security',
      });
    } finally {
      setRestorePassphrase('');
      setRestoreConfirm('');
      setRestoring(false);
    }
  };

  return (
    <section
      className={cn(
        'rounded-xl border border-white/[0.07] bg-white/[0.02] p-3',
        variant === 'advanced' && 'border-emerald-400/15 bg-gradient-to-br from-emerald-400/[0.05] to-sky-500/[0.02]',
      )}
      aria-labelledby="identity-backup-title"
    >
      <div className="flex flex-wrap items-start gap-2.5">
        <span className="grid h-9 w-9 shrink-0 place-items-center rounded-xl border border-emerald-400/25 bg-emerald-400/10 text-emerald-300">
          <ShieldCheck className="h-4 w-4" aria-hidden="true" />
        </span>
        <div className="min-w-0 flex-1">
          <h3 id="identity-backup-title" className="flex flex-wrap items-center gap-1.5 text-sm font-semibold text-white">
            Identity backup
            <Badge tone={live ? 'accent' : 'neutral'}>{live ? 'Encrypted .ombk' : 'Demo mode'}</Badge>
          </h3>
          <p className="mt-0.5 text-2xs leading-relaxed text-slate-400">
            A portable encrypted copy of this node&apos;s identity. The seed is never shown, stored or logged here.
          </p>
        </div>
      </div>

      <div className="mt-3 flex flex-wrap items-center gap-2 rounded-lg border border-white/[0.06] bg-black/20 px-2.5 py-2">
        <KeyRound className="h-3.5 w-3.5 shrink-0 text-slate-500" aria-hidden="true" />
        <span className="text-3xs uppercase tracking-[0.12em] text-slate-500">Current node id</span>
        <code className="min-w-0 flex-1 truncate font-mono text-2xs text-slate-300" title={nodeId ?? undefined}>
          {nodeId ? formatNodeId(nodeId) : '— connect to the bridge'}
        </code>
      </div>

      <Callout tone="warn" icon={AlertTriangle}>
        Anyone with the <strong>.ombk</strong> file <em>and</em> its passphrase owns this identity: they can
        impersonate this node and read its direct messages. Keep the file and passphrase in two separate safe
        places, ideally offline. There is no recovery service.
      </Callout>

      {!connected ? (
        <Callout tone="info" icon={KeyRound} title={live ? 'Connect a live bridge first' : 'Demo mode has no real identity'}>
          {live
            ? 'Add the bridge address and access token under Bridge connection, then reopen this card.'
            : 'Identity backup is disabled in demo mode because the demo mesh has no real node identity. Turn demo mode off to use a live bridge.'}
        </Callout>
      ) : null}

      <div className="mt-3 grid gap-3 md:grid-cols-2">
        <div className="rounded-lg border border-white/[0.06] bg-black/10 p-3">
          <SectionTitle>Export</SectionTitle>
          <p className="mt-1 text-2xs leading-relaxed text-slate-400">
            Creates an <code className="font-mono text-slate-300">.ombk</code> file. The backup contains only the
            identity — not messages, contacts, channels or the API token.
          </p>
          <Field
            label="Backup passphrase"
            hint="At least 8 characters; a short phrase of several words is better. This is not your bridge token."
            error={exportPassError}
            required
          >
            {({ id, describedBy }) => (
              <div className="flex items-center gap-1.5">
                <TextInput
                  id={id}
                  type={showExport ? 'text' : 'password'}
                  value={exportPassphrase}
                  onChange={(event) => setExportPassphrase(event.target.value)}
                  aria-describedby={describedBy}
                  autoComplete="new-password"
                  placeholder="a long, unique passphrase"
                  className="flex-1"
                />
                <button
                  type="button"
                  className="focus-ring grid h-8 w-8 shrink-0 place-items-center rounded-md border border-white/10 text-slate-400 hover:text-slate-200"
                  aria-label={showExport ? 'Hide passphrase' : 'Show passphrase'}
                  onClick={() => setShowExport((shown) => !shown)}
                >
                  {showExport ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                </button>
              </div>
            )}
          </Field>
          <Field label="Confirm passphrase" error={exportMismatch} required>
            {({ id, describedBy }) => (
              <TextInput
                id={id}
                type="password"
                value={exportConfirm}
                onChange={(event) => setExportConfirm(event.target.value)}
                aria-describedby={describedBy}
                autoComplete="new-password"
                placeholder="type it again"
              />
            )}
          </Field>
          {exportError ? (
            <p role="alert" className="mt-2 rounded-lg border border-rose-400/25 bg-rose-400/[0.06] px-2.5 py-2 text-2xs leading-relaxed text-rose-200">
              {exportError}
            </p>
          ) : null}
          {exportDone ? (
            <Callout tone="success" icon={CheckCircle2} title="Backup downloaded">
              {exportDone.format} backup for node <code className="font-mono">{exportDone.node_id}</code>, created{' '}
              {formatCreated(exportDone.created_ms)}. Keep the file offline and store the passphrase separately.
            </Callout>
          ) : null}
          <Button
            variant="primary"
            size="sm"
            icon={Download}
            className="mt-2"
            loading={exporting}
            disabled={!connected || Boolean(exportPassError) || Boolean(exportMismatch) || !exportConfirm}
            onClick={() => void handleExport()}
          >
            Download backup
          </Button>
        </div>

        <div className="rounded-lg border border-white/[0.06] bg-black/10 p-3">
          <SectionTitle>Restore</SectionTitle>
          <p className="mt-1 text-2xs leading-relaxed text-slate-400">
            Writes the seed to the bridge. It verifies the passphrase and file first; a failed restore changes
            nothing. The running bridge keeps its current identity until it restarts.
          </p>
          <Field label="Backup file" hint="The .ombk file you exported earlier. It is checked before anything is written." required>
            {({ id }) => (
              <input
                id={id}
                ref={fileInput}
                type="file"
                accept=".ombk,application/octet-stream"
                className="field-shell block w-full cursor-pointer text-2xs text-slate-400 file:mr-2 file:rounded-md file:border-0 file:bg-white/10 file:px-2 file:py-1 file:text-2xs file:text-slate-200"
                onChange={(event) => {
                  setRestoreFile(event.target.files?.[0] ?? null);
                  setRestoreError(null);
                }}
              />
            )}
          </Field>
          <Field
            label="Backup passphrase"
            hint="The passphrase that was used when this file was exported."
            error={restorePassError}
            required
          >
            {({ id, describedBy }) => (
              <div className="flex items-center gap-1.5">
                <TextInput
                  id={id}
                  type={showRestore ? 'text' : 'password'}
                  value={restorePassphrase}
                  onChange={(event) => setRestorePassphrase(event.target.value)}
                  aria-describedby={describedBy}
                  autoComplete="off"
                  placeholder="backup passphrase"
                  className="flex-1"
                />
                <button
                  type="button"
                  className="focus-ring grid h-8 w-8 shrink-0 place-items-center rounded-md border border-white/10 text-slate-400 hover:text-slate-200"
                  aria-label={showRestore ? 'Hide passphrase' : 'Show passphrase'}
                  onClick={() => setShowRestore((shown) => !shown)}
                >
                  {showRestore ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                </button>
              </div>
            )}
          </Field>
          <Field
            label="Type RESTORE to confirm"
            hint="This is deliberate: it overwrites the identity key file. A restart is required to activate it."
            error={confirmError}
            required
          >
            {({ id, describedBy }) => (
              <TextInput
                id={id}
                value={restoreConfirm}
                onChange={(event) => setRestoreConfirm(event.target.value)}
                aria-describedby={describedBy}
                autoComplete="off"
                placeholder="RESTORE"
              />
            )}
          </Field>
          {restoreError ? (
            <p role="alert" className="mt-2 rounded-lg border border-rose-400/25 bg-rose-400/[0.06] px-2.5 py-2 text-2xs leading-relaxed text-rose-200">
              {restoreError}
            </p>
          ) : null}
          {restoreDone ? (
            <Callout tone="warn" icon={FileUp} title="Seed written — restart required">
              The restored node id is <code className="font-mono">{restoreDone.node_id}</code>. The bridge still
              uses the current identity until you restart it; then re-add contacts/QR codes that belonged to the
              old identity.
            </Callout>
          ) : null}
          <Button
            variant="secondary"
            size="sm"
            icon={Upload}
            className="mt-2"
            loading={restoring}
            disabled={!connected || !restoreFile || Boolean(restorePassError) || restoreConfirm !== 'RESTORE'}
            onClick={() => void handleRestore()}
          >
            Restore backup
          </Button>
        </div>
      </div>

      <p className="mt-3 text-3xs leading-relaxed text-slate-500">
        The passphrase is held only while the request runs and is cleared afterwards; it is never saved in the
        panel, a URL, the activity log or the bridge response. Need the full procedure?{' '}
        <HelpLink topic="security">Read “Back up your identity”</HelpLink>.
      </p>
    </section>
  );
}
