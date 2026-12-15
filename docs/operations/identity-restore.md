# Restoring an identity backup

This note is for the operator who has a `.ombk` identity backup and needs to put it back on a
bridge. The normative format/security contract is
[`docs/design/identity-backup.md`](../design/identity-backup.md). The user-facing steps are in the
Help Center topic **Security and privacy → Back up your identity**.

> **Restore is not a live rotation.** The bridge verifies the backup and writes the new seed to
> `identity.key`, then returns `restart_required: true`. The running engine keeps the old identity
> until you restart the bridge. Contacts, QR codes, announces and backbone peers still see the old
> node id until that restart.

## Before you start

1. Keep the backup file and its passphrase in separate places (for example an offline USB stick and
   a password manager). **Anyone with both owns this identity.** There is no recovery service.
2. Make a fresh export of the current identity first (Settings → Identity backup → Export, or
   `POST /api/identity/backup`). A restore replaces the identity file, so an untested backup plus a
   failed restore would otherwise be unrecoverable.
3. Know which data directory the bridge uses. The default is `~/.local/share/openmesh`, and the
   seed lives at `<data-dir>/identity.key`.
4. If the bridge encrypts its seed at rest with `OPENMESH_IDENTITY_KEY_FILE`, that key file must be
   readable when the bridge starts after the restore. Restore writes through the same at-rest
   envelope; it never downgrades an encrypted seed to plaintext.

## Restore from the web UI

1. Open **Settings → Identity backup** (under **Identity** in Advanced mode).
2. In the card's **Restore** section, pick the `.ombk` file, enter its passphrase and type `RESTORE` when asked.
3. A `202` success means the seed file was written. The card shows the incoming node id and the
   restart notice; the currently displayed node id does **not** change yet. If you see
   "Wrong passphrase or damaged file", nothing was written.
4. Restart the bridge process (commands below), then reload the panel.

## Restore through the API

```bash
TOKEN=$(cat ~/.config/openmesh/bridge-token)
BACKUP=$(base64 -w0 my-identity.ombk)
curl -sS -X POST http://127.0.0.1:8787/api/identity/restore \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{\"confirm\":true,\"passphrase\":\"…\",\"backup\":\"$BACKUP\"}"
```

Expected: `202 {"ok":true,"node_id":"…","restart_required":true}`. `401` means a bad/missing token,
`400` a bad request/file, `409` a wrong passphrase, tampered file or unsupported version, `413` an
oversized file and `429` too many attempts. The passphrase and backup must not be put in URLs,
shell history or logs; prefer the web UI on a shared machine.

## Restart the bridge

Use the same service/container that normally runs the bridge:

```bash
# systemd user service
systemctl --user restart openmesh-backbone.service
# systemd system service
sudo systemctl restart openmesh-backbone.service
# Docker Compose deployment
docker restart openmesh-backbone
# foreground process
# stop it (Ctrl-C) and start the same command again
```

The identity is loaded only at startup, so a reload (or a new browser tab) is not enough; the
process must restart.

## Verify

1. Confirm the bridge started cleanly and the API answers:
   `curl -sS http://127.0.0.1:8787/api/health`.
2. Read the node id and compare it with the `node_id` from the restore response:

   ```bash
   TOKEN=$(cat ~/.config/openmesh/bridge-token)
   curl -sS -H "Authorization: Bearer $TOKEN" \
     http://127.0.0.1:8787/api/setup/state | grep -o '"node_id":"[0-9a-f]*"'
   ```

3. On an encrypted-at-rest host, confirm `identity.key` still starts with the `OMSEEDV2` envelope,
   not plaintext.
4. Re-add or re-verify contacts and channels whose QR codes referenced the previous identity. Old
   announces are signed by the old key and become invalid for this node.
5. Export a fresh backup of the restored identity and test a restore in a disposable data directory
   before relying on it.

## If something goes wrong

| Symptom | Meaning | Action |
| --- | --- | --- |
| `409 wrong_passphrase_or_tampered` | The passphrase is wrong or the file is damaged. | Try again carefully; nothing was written. Check the file hash/transfer rather than editing it. |
| `409 unsupported_version` | Backup from a newer format version. | Update the bridge; do not hand-edit the file. |
| `500` after restore | The seed was valid but the file could not be written. | Check data-directory ownership/permissions and free space; the old identity file is unchanged. |
| Node id unchanged after restart | The bridge did not load the new file, or was not restarted. | Check the service actually restarted, `--data-dir`/volume is the one you restored into, and `identity.key` timestamp/permissions. |
| Restored identity but no contacts | Expected: contacts and QR codes belong to the old node id. | Re-add contacts with the restored node's QR code. |

Do not delete the old identity file or the pre-restore export until the restored node id is visible
in the panel and a test announce succeeds.
