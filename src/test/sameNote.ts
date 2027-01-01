/** The notes of `casesOfSameNote` in docs/sync-rules-fixture.json, which differ in no more than each case says */
import rules from '../../docs/sync-rules-fixture.json';
import type { LocalItem, PullAction, RemoteItem } from '../lib/services/pullRules';
import { readBody, type JsonValue, type NoteBody } from '../lib/services/sealedBody';
import { deriveSyncKeys, revisionId } from '../lib/services/sealedFormat';
import { SYNC_KEY, token } from './sealedVault';

export interface SameNoteCase {
  name: string;
  local: LocalItem & { state: 'live' };
  remote: RemoteItem & { state: 'live'; token: string; chain: string[] };
  /** Each with what this device has, and then what the server has. Null is none */
  differs: Record<string, [JsonValue, JsonValue]>;
  action: PullAction;
}

/** Both as this client reads them */
export async function caseBodies({ local, remote, differs }: SameNoteCase): Promise<{ own: NoteBody; theirs: NoteBody }> {
  const keys = await deriveSyncKeys(SYNC_KEY);
  const body = async (side: 0 | 1, chain: string[]) => {
    const hashChain = chain.map(token);
    const over = Object.fromEntries(Object.entries(differs).map(([field, values]) => [field, values[side]]));
    const json = JSON.stringify({ ...rules.sameNote, ...over, contentHash: hashChain[0], parentHash: hashChain[1] ?? null, hashChain });
    const { id } = rules.sameNote;
    const read = await readBody({ kind: 'note', id, rev: await revisionId(keys, 'note', id, hashChain[0]) }, new TextEncoder().encode(json), keys);
    if (!read.ok) throw new Error(`no note can be like that: ${JSON.stringify(read.refusal)}`);
    return read.body as NoteBody;
  };
  return { own: await body(0, local.chain), theirs: await body(1, remote.chain) };
}
