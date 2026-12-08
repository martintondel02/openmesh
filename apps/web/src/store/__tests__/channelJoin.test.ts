import { describe, expect, it } from 'vitest';
import { selectJoinedChannel } from '../app';
import { MockTransport } from '../../lib/mock/transport';
import type { ConfigChannel, Envelope } from '../../types/api';

const FAMILY_ID = 'f0e1d2c3b4a59687';
const OTHER_ID = '0011223344556677';

function channel(partial: Partial<ConfigChannel> & { channel_id: string; name: string }): ConfigChannel {
  return { psk_set: true, ...partial };
}

describe('live channel join snapshot selection', () => {
  it('returns the channel that appeared in the correlated snapshot', () => {
    const result = selectJoinedChannel(
      new Set<string>(),
      [channel({ channel_id: FAMILY_ID, name: 'familien' })],
      'familien',
    );
    expect(result).toEqual({ channel_id: FAMILY_ID, name: 'familien' });
  });

  it('supports an idempotent re-join of an existing channel', () => {
    const result = selectJoinedChannel(
      new Set([FAMILY_ID]),
      [channel({ channel_id: FAMILY_ID, name: 'familien' })],
      'familien',
    );
    expect(result?.channel_id).toBe(FAMILY_ID);
  });

  it('keeps the built-in public flag', () => {
    const result = selectJoinedChannel(
      new Set<string>(),
      [channel({ channel_id: FAMILY_ID, name: 'Public Mesh', public: true })],
      'Public Mesh',
    );
    expect(result).toEqual({ channel_id: FAMILY_ID, name: 'Public Mesh', public: true });
  });

  it('refuses ambiguous or missing matches instead of opening an undefined thread', () => {
    // Two existing channels with the same name and no new one: cannot tell which was joined.
    expect(
      selectJoinedChannel(
        new Set([FAMILY_ID, OTHER_ID]),
        [
          channel({ channel_id: FAMILY_ID, name: 'familien' }),
          channel({ channel_id: OTHER_ID, name: 'familien' }),
        ],
        'familien',
      ),
    ).toBeNull();
    // Two new channels with the same name in one snapshot.
    expect(
      selectJoinedChannel(
        new Set<string>(),
        [
          channel({ channel_id: FAMILY_ID, name: 'familien' }),
          channel({ channel_id: OTHER_ID, name: 'familien' }),
        ],
        'familien',
      ),
    ).toBeNull();
    // No snapshot row at all.
    expect(selectJoinedChannel(new Set<string>(), [], 'familien')).toBeNull();
    expect(
      selectJoinedChannel(new Set<string>(), [channel({ channel_id: FAMILY_ID, name: 'other' })], 'familien'),
    ).toBeNull();
    // Empty/whitespace name never produces a bogus id.
    expect(selectJoinedChannel(new Set<string>(), [], '   ')).toBeNull();
  });
});

describe('demo transport join reply shape', () => {
  it('answers join_channel with a correlated channels snapshot, like the live bridge', async () => {
    const transport = new MockTransport({ statusIntervalMs: 0, activityIntervalMs: 0 });
    const events: Envelope[] = [];
    transport.onEvent((event) => events.push(event));
    transport.connect();
    const commandId = transport.send('join_channel', { name: 'familien', psk: 'x' });
    await new Promise((resolve) => setTimeout(resolve, 200));

    const reply = events.find((event) => event.type === 'channels' && event.id === commandId);
    expect(reply).toBeTruthy();
    const channels = ((reply?.data as { channels?: ConfigChannel[] } | undefined)?.channels ?? []);
    expect(channels.some((entry) => entry.name === 'familien')).toBe(true);
    // `channel_created` is reserved for create_channel.
    expect(events.some((event) => event.type === 'channel_created' && event.id === commandId)).toBe(false);
    // The same snapshot must produce a usable result through the join selector.
    expect(selectJoinedChannel(new Set<string>(), channels, 'familien')?.channel_id).toMatch(/^[0-9a-f]{16}$/);
    transport.dispose();
  });
});
