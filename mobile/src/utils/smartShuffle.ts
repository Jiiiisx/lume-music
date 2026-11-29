import type { Track } from '../types';

function stripBracketedSuffixes(input: string): string {
  let out = '';
  let parenDepth = 0;
  let bracketDepth = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === '(') parenDepth += 1;
    else if (ch === ')') parenDepth = Math.max(0, parenDepth - 1);
    else if (ch === '[') bracketDepth += 1;
    else if (ch === ']') bracketDepth = Math.max(0, bracketDepth - 1);
    else if (parenDepth === 0 && bracketDepth === 0) out += ch;
  }
  const dashIdx = out.indexOf(' - ');
  if (dashIdx >= 0) {
    const tail = out.slice(dashIdx + 3).toLowerCase();
    if (
      tail.includes('remaster') ||
      tail.includes('official') ||
      tail.includes('audio') ||
      tail.includes('video') ||
      tail.includes('lyric') ||
      tail.includes('radio edit') ||
      tail.includes('live')
    ) {
      out = out.slice(0, dashIdx);
    }
  }
  return out;
}

function normalizeToken(input: string): string {
  return input
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .trim();
}

export function primaryArtistKey(track: Track): string {
  return normalizeToken(track.artists[0] ?? 'unknown');
}

export function trackIdentityKey(track: Track): string {
  const cleanTitle = normalizeToken(stripBracketedSuffixes(track.title));
  const artist = primaryArtistKey(track);
  return `${cleanTitle}::${artist}`;
}

export function pickSmartSeeds(
  queue: Track[],
  activeTrack: Track | null,
  smartUids: Set<string>,
  maxSeeds = 3
): Track[] {
  if (maxSeeds <= 0 || queue.length === 0) return [];
  const seeds: Track[] = [];
  const usedUids = new Set<string>();
  const usedArtists = new Set<string>();

  if (activeTrack && !smartUids.has(activeTrack.uid)) {
    seeds.push(activeTrack);
    usedUids.add(activeTrack.uid);
    usedArtists.add(primaryArtistKey(activeTrack));
  }
  if (seeds.length >= maxSeeds) return seeds;

  const originals = queue.filter((t) => !smartUids.has(t.uid) && !usedUids.has(t.uid));
  // Fisher-Yates shuffle copy for diverse seed sampling across the playlist.
  for (let i = originals.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [originals[i], originals[j]] = [originals[j], originals[i]];
  }

  for (const track of originals) {
    if (seeds.length >= maxSeeds) break;
    const artist = primaryArtistKey(track);
    if (!usedArtists.has(artist)) {
      usedArtists.add(artist);
      usedUids.add(track.uid);
      seeds.push(track);
    }
  }

  for (const track of originals) {
    if (seeds.length >= maxSeeds) break;
    if (!usedUids.has(track.uid)) {
      usedUids.add(track.uid);
      seeds.push(track);
    }
  }

  if (seeds.length === 0 && activeTrack) {
    seeds.push(activeTrack);
  }
  return seeds;
}

export function countUpcomingSmartTracks(
  queue: Track[],
  currentIdx: number,
  smartUids: Set<string>,
  windowSize = 15
): number {
  if (queue.length === 0 || smartUids.size === 0) return 0;
  const start = Math.max(0, currentIdx + 1);
  const end = Math.min(queue.length, start + windowSize);
  let count = 0;
  for (let i = start; i < end; i++) {
    if (smartUids.has(queue[i].uid)) count += 1;
  }
  return count;
}

function pickDiverseIndex(
  pool: Track[],
  prevArtist: string,
  nextArtist: string | null
): number {
  const ideal = pool.findIndex((t) => {
    const a = primaryArtistKey(t);
    return a !== prevArtist && a !== nextArtist;
  });
  if (ideal >= 0) return ideal;
  const diffPrev = pool.findIndex((t) => primaryArtistKey(t) !== prevArtist);
  return diffPrev >= 0 ? diffPrev : 0;
}

/**
 * Interleaves Smart Shuffle recommendations after every `everyN` original tracks
 * ahead of `currentIdx`, matching Spotify's 1-in-3 cadence while avoiding duplicates
 * and consecutive identical artists.
 */
export function interleaveSmartRecommendations(
  queue: Track[],
  currentIdx: number,
  smartUids: Set<string>,
  recommendations: Track[],
  everyN = 3
): { nextQueue: Track[]; nextSmartUids: Set<string>; insertedCount: number } {
  const nextQueue = [...queue];
  const nextSmartUids = new Set(smartUids);
  if (nextQueue.length === 0 || recommendations.length === 0) {
    return { nextQueue, nextSmartUids, insertedCount: 0 };
  }

  const interval = Math.max(1, everyN);
  const seenUids = new Set(nextQueue.map((t) => t.uid));
  const seenKeys = new Set(nextQueue.map(trackIdentityKey));

  const pool: Track[] = [];
  for (const track of recommendations) {
    const key = trackIdentityKey(track);
    if (!seenUids.has(track.uid) && !seenKeys.has(key)) {
      seenUids.add(track.uid);
      seenKeys.add(key);
      pool.push(track);
    }
  }
  if (pool.length === 0) {
    return { nextQueue, nextSmartUids, insertedCount: 0 };
  }

  let insertedCount = 0;
  let i = Math.max(0, currentIdx);
  let origSinceSmart = 0;

  while (i < nextQueue.length && pool.length > 0) {
    const cur = nextQueue[i];
    if (nextSmartUids.has(cur.uid)) {
      origSinceSmart = 0;
      i += 1;
      continue;
    }

    origSinceSmart += 1;
    if (origSinceSmart >= interval) {
      const nextTrack = nextQueue[i + 1];
      const nextIsSmart = nextTrack ? nextSmartUids.has(nextTrack.uid) : false;
      if (!nextIsSmart) {
        const prevArtist = primaryArtistKey(cur);
        const nextArtist = nextTrack ? primaryArtistKey(nextTrack) : null;
        const pickIdx = pickDiverseIndex(pool, prevArtist, nextArtist);
        const [chosen] = pool.splice(pickIdx, 1);
        nextQueue.splice(i + 1, 0, chosen);
        nextSmartUids.add(chosen.uid);
        insertedCount += 1;
        origSinceSmart = 0;
        i += 2;
        continue;
      }
    }
    i += 1;
  }

  // Short queue fallback (e.g. single song or last 1-2 songs of playlist).
  if (insertedCount === 0 && pool.length > 0) {
    const tailSlots = nextQueue.length <= 2 ? 3 : 1;
    for (let s = 0; s < tailSlots && pool.length > 0; s++) {
      const prevArtist =
        nextQueue.length > 0 ? primaryArtistKey(nextQueue[nextQueue.length - 1]) : '';
      const pickIdx = pickDiverseIndex(pool, prevArtist, null);
      const [chosen] = pool.splice(pickIdx, 1);
      nextQueue.push(chosen);
      nextSmartUids.add(chosen.uid);
      insertedCount += 1;
    }
  }

  return { nextQueue, nextSmartUids, insertedCount };
}

export function stripSmartTracksFromQueue(
  queue: Track[],
  currentIdx: number,
  smartUids: Set<string>,
  keepActiveIfSmart = true
): { nextQueue: Track[]; nextIdx: number; nextSmartUids: Set<string> } {
  if (smartUids.size === 0) {
    return { nextQueue: [...queue], nextIdx: currentIdx, nextSmartUids: new Set() };
  }
  const active = currentIdx >= 0 && currentIdx < queue.length ? queue[currentIdx] : null;
  const nextQueue: Track[] = [];
  let nextIdx = -1;
  const nextSmartUids = new Set<string>();

  for (let i = 0; i < queue.length; i++) {
    const track = queue[i];
    const isSmart = smartUids.has(track.uid);
    const keep = !isSmart || (keepActiveIfSmart && i === currentIdx);
    if (keep) {
      if (i === currentIdx) {
        nextIdx = nextQueue.length;
      }
      nextQueue.push(track);
      if (isSmart) {
        nextSmartUids.add(track.uid);
      }
    }
  }

  if (nextIdx === -1 && nextQueue.length > 0) {
    nextIdx = active ? Math.max(0, nextQueue.findIndex((t) => t.uid === active.uid)) : 0;
  }

  return { nextQueue, nextIdx, nextSmartUids };
}
