import { createHash } from 'node:crypto';
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { crc32, deflateSync, zstdCompressSync } from 'node:zlib';
import Database from 'better-sqlite3';

/**
 * Deterministic generators for large import fixtures (Anki `.apkg` and srep
 * native archives). Nothing here is committed as a binary: the large import
 * spec builds the package in a temp directory, on the fly, from a seed.
 *
 * A package is `media` small files (mostly PNG, some MP3, each referenced by a
 * note) plus `notes` notes spread over a few hundred nested decks, with review
 * history on a third of the cards. The archive is written with STORE (no
 * compression), like the media in a real Anki export, so its size on disk is
 * the sum of its files.
 */

export type PackageSpec = {
  /** Notes in the package. Must be at least `media`. */
  notes: number;
  /** Referenced media files, one per note for the first `media` notes. */
  media: number;
  /** Approximate size of the finished archive, in bytes. */
  targetBytes: number;
  /** Changes every byte of every media file and every note GUID. */
  seed: string;
  /** Word at the start of every note's text (default `large`), for telling packages apart in a search. */
  prefix?: string;
};

export type MediaSample = { name: string; sha256: string; mime: string; size: number };

export type PackageInfo = {
  path: string;
  bytes: number;
  counts: { notes: number; cards: number; decks: number; reviews: number; media: number };
  /** Unique text that exactly one note contains: `search(i)` finds note `i`. */
  search: (noteIndex: number) => string;
  /** Media for notes 0, media/2 and the last referenced one (mime and size included). */
  samples: MediaSample[];
  /** Number of entries that must be reported as skipped media (HTML etc.). */
  skippedMedia: number;
  dispose: () => void;
};

const KEEP_DECKS_PER_SECTION = 7;
const SECTIONS = 40;
const UNREFERENCED_MEDIA = 40;
const HTML_ENTRIES = 3;

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function seedOf(text: string): number {
  return createHash('sha256').update(text).digest().readUInt32LE(0);
}

function noise(size: number, seed: string): Buffer {
  const out = Buffer.allocUnsafe(size);
  const rand = mulberry32(seedOf(seed));
  let i = 0;
  for (; i + 4 <= size; i += 4) {
    out.writeUInt32LE((rand() * 4294967296) >>> 0, i);
  }
  for (; i < size; i += 1) {
    out[i] = (rand() * 256) | 0;
  }
  return out;
}

function chunk(type: string, data: Buffer): Buffer {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(data.length, 0);
  head.write(type, 4, 'latin1');
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([head.subarray(4), data])), 0);
  return Buffer.concat([head, data, crc]);
}

/** A valid RGB PNG of roughly `size` bytes whose pixels are seeded noise. */
export function makePng(size: number, seed: string): Buffer {
  const width = 96;
  const rowBytes = 1 + width * 3;
  const rows = Math.max(1, Math.round((size - 100) / rowBytes));
  const raw = noise(rows * rowBytes, seed);
  for (let r = 0; r < rows; r += 1) {
    raw[r * rowBytes] = 0;
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(rows, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw, { level: 0 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

export function makeMp3(size: number, seed: string): Buffer {
  return Buffer.concat([
    Buffer.from([0x49, 0x44, 0x33, 0x03, 0, 0, 0, 0, 0, 0]),
    noise(Math.max(16, size - 10), seed),
  ]);
}

/** Streaming writer for an uncompressed zip with at most 65,535 entries. */
class StoredZip {
  private readonly fd: number;
  private offset = 0;
  private readonly central: Buffer[] = [];

  constructor(path: string) {
    this.fd = openSync(path, 'w');
  }

  add(name: string, data: Buffer): void {
    const nameBytes = Buffer.from(name, 'utf8');
    const crc = crc32(data);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6);
    local.writeUInt16LE(0, 8);
    local.writeUInt16LE(0, 10);
    local.writeUInt16LE(0x21, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBytes.length, 26);
    local.writeUInt16LE(0, 28);
    const entry = Buffer.alloc(46);
    entry.writeUInt32LE(0x02014b50, 0);
    entry.writeUInt16LE(20, 4);
    entry.writeUInt16LE(20, 6);
    entry.writeUInt16LE(0x0800, 8);
    entry.writeUInt16LE(0, 10);
    entry.writeUInt16LE(0, 12);
    entry.writeUInt16LE(0x21, 14);
    entry.writeUInt32LE(crc, 16);
    entry.writeUInt32LE(data.length, 20);
    entry.writeUInt32LE(data.length, 24);
    entry.writeUInt16LE(nameBytes.length, 28);
    entry.writeUInt32LE(this.offset, 42);
    this.central.push(Buffer.concat([entry, nameBytes]));
    for (const part of [local, nameBytes, data]) {
      let written = 0;
      while (written < part.length) {
        written += writeSync(this.fd, part, written, part.length - written);
      }
    }
    this.offset += local.length + nameBytes.length + data.length;
  }

  finish(): number {
    if (this.central.length > 65_535) {
      throw new Error('too many zip entries for the classic zip format');
    }
    const directory = Buffer.concat(this.central);
    const end = Buffer.alloc(22);
    end.writeUInt32LE(0x06054b50, 0);
    end.writeUInt16LE(this.central.length, 8);
    end.writeUInt16LE(this.central.length, 10);
    end.writeUInt32LE(directory.length, 12);
    end.writeUInt32LE(this.offset, 16);
    for (const part of [directory, end]) {
      writeSync(this.fd, part);
    }
    closeSync(this.fd);
    return this.offset + directory.length + end.length;
  }
}

const pad = (n: number): string => String(n).padStart(6, '0');

type MediaFile = { name: string; data: Buffer; mime: string; referenced: boolean };

/** `overheadPerNote`: bytes the non-media parts of the archive take per note, so the whole file lands near `targetBytes`. */
function* mediaFiles(spec: PackageSpec, overheadPerNote: number): Generator<MediaFile> {
  const total = spec.media + UNREFERENCED_MEDIA;
  const budget = spec.targetBytes - spec.notes * overheadPerNote;
  const average = Math.max(256, Math.floor(budget / total));
  const rand = mulberry32(seedOf(`${spec.seed}:sizes`));
  for (let j = 0; j < total; j += 1) {
    const size = Math.round(average * (0.5 + rand()));
    const referenced = j < spec.media;
    const sound = j % 10 === 9;
    const stem = referenced ? '' : 'spare-';
    yield sound
      ? {
          name: `${stem}snd-${pad(j)}.mp3`,
          data: makeMp3(size, `${spec.seed}:media:${j}`),
          mime: 'audio/mpeg',
          referenced,
        }
      : {
          name: `${stem}img-${pad(j)}.png`,
          data: makePng(size, `${spec.seed}:media:${j}`),
          mime: 'image/png',
          referenced,
        };
  }
  for (let h = 0; h < HTML_ENTRIES; h += 1) {
    yield {
      name: `page-${h}.html`,
      data: Buffer.from(`<html><script>alert(${h})</script></html>`),
      mime: 'text/html',
      referenced: false,
    };
  }
}

function mediaReference(name: string): string {
  return name.endsWith('.mp3') ? `[sound:${name}]` : `<img src="${name}">`;
}

type Plan = {
  deckPaths: string[];
  /** Per note: deck path index, cloze or basic. */
  noteDeck: number[];
  expected: PackageInfo['counts'];
  reviewCard: (noteIndex: number) => boolean;
};

function plan(spec: PackageSpec): Plan {
  const deckPaths: string[] = [];
  const deckSet = new Set<string>();
  const noteDeck: number[] = [];
  const index = new Map<string, number>();
  const add = (path: string): void => {
    const parts = path.split('::');
    for (let n = 1; n <= parts.length; n += 1) {
      const p = parts.slice(0, n).join('::');
      if (!deckSet.has(p)) {
        deckSet.add(p);
      }
    }
  };
  for (let i = 0; i < spec.notes; i += 1) {
    const path = `${notePrefix(spec)}::Section ${pad(i % SECTIONS)}::Part ${i % KEEP_DECKS_PER_SECTION}`;
    let at = index.get(path);
    if (at === undefined) {
      at = deckPaths.length;
      deckPaths.push(path);
      index.set(path, at);
      add(path);
    }
    noteDeck.push(at);
  }
  const cloze = (i: number): boolean => i % 10 === 9;
  const reviewCard = (i: number): boolean => !cloze(i) && i % 3 === 0;
  let cards = 0;
  let reviews = 0;
  for (let i = 0; i < spec.notes; i += 1) {
    cards += cloze(i) ? 2 : 1;
    reviews += reviewCard(i) ? 3 : 0;
  }
  return {
    deckPaths,
    noteDeck,
    reviewCard,
    expected: {
      notes: spec.notes,
      cards,
      decks: deckSet.size,
      reviews,
      media: spec.media,
    },
  };
}

const notePrefix = (spec: PackageSpec): string => spec.prefix ?? 'large';

function noteText(spec: PackageSpec, i: number): { front: string; back: string } {
  return {
    front: `${notePrefix(spec)}-q-${pad(i)} What does item ${i} stand for?`,
    back: `${notePrefix(spec)}-a-${pad(i)} It stands for the number ${i * 7 + 3}.`,
  };
}

const ANKI_CRT = 1_700_000_000;
const NOTE_ID_BASE = 1_600_000_000_000;
const CARD_ID_BASE = 1_650_000_000_000;
const REVIEW_ID_BASE = 1_690_000_000_000;

/** `legacy`: collection.anki2 with JSON models. `modern`: Anki 2.1.50+ default, zstd + schema 18. */
export type ApkgLayout = 'legacy' | 'modern';

function varint(value: number): Buffer {
  const out: number[] = [];
  let v = value;
  while (v >= 0x80) {
    out.push((v & 0x7f) | 0x80);
    v = Math.floor(v / 128);
  }
  out.push(v);
  return Buffer.from(out);
}

const pbBytes = (field: number, data: Buffer | string): Buffer => {
  const body = typeof data === 'string' ? Buffer.from(data) : data;
  return Buffer.concat([varint(field * 8 + 2), varint(body.length), body]);
};
const pbVarint = (field: number, value: number): Buffer =>
  Buffer.concat([varint(field * 8), varint(value)]);

/** Schema 18 note types, fields, templates and decks, as the newer Anki writes them. */
function fillModernSchema(db: Database.Database, p: Plan): void {
  db.exec(`
    CREATE TABLE notetypes (id integer primary key, name text, mtime_secs integer, usn integer, config blob);
    CREATE TABLE fields (ntid integer, ord integer, name text, config blob);
    CREATE TABLE templates (ntid integer, ord integer, name text, mtime_secs integer, usn integer, config blob);
    CREATE TABLE decks (id integer primary key, name text, mtime_secs integer, usn integer, common blob, kind blob);
  `);
  const types: [number, string, number, string[], [string, string]][] = [
    [
      1001,
      'Large Basic',
      0,
      ['Front', 'Back'],
      ['{{Front}}', '{{FrontSide}}<hr id=answer>{{Back}}'],
    ],
    [
      1002,
      'Large Cloze',
      1,
      ['Text', 'Back Extra'],
      ['{{cloze:Text}}', '{{cloze:Text}}<br>{{Back Extra}}'],
    ],
  ];
  for (const [id, name, kind, fields, [front, back]] of types) {
    db.prepare('INSERT INTO notetypes VALUES (?,?,0,0,?)').run(
      id,
      name,
      Buffer.concat([pbVarint(1, kind), pbVarint(2, 0), pbBytes(3, '.card{}')]),
    );
    fields.forEach((field, ord) =>
      db.prepare("INSERT INTO fields VALUES (?,?,?,x'')").run(id, ord, field),
    );
    db.prepare('INSERT INTO templates VALUES (?,0,?,0,0,?)').run(
      id,
      kind === 1 ? 'Cloze' : 'Card 1',
      Buffer.concat([pbBytes(1, front), pbBytes(2, back)]),
    );
  }
  db.prepare("INSERT INTO decks VALUES (1,'Default',0,0,x'',x'')").run();
  p.deckPaths.forEach((path, n) => {
    db.prepare("INSERT INTO decks VALUES (?,?,0,0,x'',x'')").run(
      100 + n,
      path.split('::').join('\u001f'),
    );
  });
}

function buildAnkiDb(
  spec: PackageSpec,
  p: Plan,
  refs: Map<number, string>,
  file: string,
  layout: ApkgLayout,
): void {
  const db = new Database(file);
  try {
    db.pragma('journal_mode = DELETE');
    db.exec(`
      CREATE TABLE col (id integer primary key, crt integer, mod integer, scm integer, ver integer, dty integer, usn integer, ls integer, conf text, models text, decks text, dconf text, tags text);
      CREATE TABLE notes (id integer primary key, guid text, mid integer, mod integer, usn integer, tags text, flds text, sfld integer, csum integer, flags integer, data text);
      CREATE TABLE cards (id integer primary key, nid integer, did integer, ord integer, mod integer, usn integer, type integer, queue integer, due integer, ivl integer, factor integer, reps integer, lapses integer, left integer, odue integer, odid integer, flags integer, data text);
      CREATE TABLE revlog (id integer primary key, cid integer, usn integer, ease integer, ivl integer, lastIvl integer, factor integer, time integer, type integer);
    `);
    const models = {
      '1001': {
        id: 1001,
        name: 'Large Basic',
        type: 0,
        sortf: 0,
        css: '.card{}',
        flds: [
          { name: 'Front', ord: 0 },
          { name: 'Back', ord: 1 },
        ],
        tmpls: [
          {
            name: 'Card 1',
            ord: 0,
            qfmt: '{{Front}}',
            afmt: '{{FrontSide}}<hr id=answer>{{Back}}',
          },
        ],
      },
      '1002': {
        id: 1002,
        name: 'Large Cloze',
        type: 1,
        sortf: 0,
        css: '',
        flds: [
          { name: 'Text', ord: 0 },
          { name: 'Back Extra', ord: 1 },
        ],
        tmpls: [
          {
            name: 'Cloze',
            ord: 0,
            qfmt: '{{cloze:Text}}',
            afmt: '{{cloze:Text}}<br>{{Back Extra}}',
          },
        ],
      },
    };
    const decks: Record<string, unknown> = { '1': { id: 1, name: 'Default', dyn: 0, conf: 1 } };
    p.deckPaths.forEach((path, n) => {
      decks[String(100 + n)] = { id: 100 + n, name: path, dyn: 0, conf: 1 };
    });
    const dconf = {
      '1': {
        id: 1,
        name: 'Large preset',
        new: { perDay: 20, delays: [1, 10] },
        rev: { perDay: 200, maxIvl: 36500 },
        lapse: { delays: [10] },
      },
    };
    if (layout === 'modern') {
      db.prepare("INSERT INTO col VALUES (1,?,0,0,18,0,0,0,'','','','','')").run(ANKI_CRT);
      fillModernSchema(db, p);
    } else {
      db.prepare("INSERT INTO col VALUES (1,?,0,0,11,0,0,0,'{}',?,?,?,'{}')").run(
        ANKI_CRT,
        JSON.stringify(models),
        JSON.stringify(decks),
        JSON.stringify(dconf),
      );
    }
    const insertNote = db.prepare("INSERT INTO notes VALUES (?,?,?,1700000000,-1,?,?,'',0,0,'')");
    const insertCard = db.prepare(
      'INSERT INTO cards VALUES (?,?,?,?,0,-1,?,?,?,?,2500,3,0,0,0,0,0,?)',
    );
    const insertRev = db.prepare('INSERT INTO revlog VALUES (?,?,-1,?,10,5,2500,4000,1)');
    let cardId = CARD_ID_BASE;
    let revId = REVIEW_ID_BASE;
    db.transaction(() => {
      for (let i = 0; i < spec.notes; i += 1) {
        const text = noteText(spec, i);
        const media = refs.get(i);
        const cloze = i % 10 === 9;
        const flds = cloze
          ? `{{c1::${text.front}}} and {{c2::${text.back}}}\u001f${media ? mediaReference(media) : ''}`
          : `${text.front}\u001f${text.back}${media ? ` ${mediaReference(media)}` : ''}`;
        const nid = NOTE_ID_BASE + i;
        insertNote.run(
          nid,
          `${spec.seed}-g${pad(i)}`,
          cloze ? 1002 : 1001,
          ` large s${i % SECTIONS} `,
          flds,
        );
        const did = 100 + (p.noteDeck[i] ?? 0);
        const ords = cloze ? [0, 1] : [0];
        for (const ord of ords) {
          cardId += 1;
          const review = p.reviewCard(i);
          // (id, nid, did, ord, type, queue, due, ivl, factor-less list follows the schema)
          insertCard.run(
            cardId,
            nid,
            did,
            ord,
            review ? 2 : 0,
            review ? 2 : 0,
            review ? 100 + (i % 50) : i,
            review ? 5 + (i % 60) : 0,
            '',
          );
          if (review) {
            for (const ease of [3, 3, 4]) {
              revId += 60_000;
              insertRev.run(revId, cardId, ease);
            }
          }
        }
      }
    })();
  } finally {
    db.close();
  }
}

function referencedMedia(spec: PackageSpec): Map<number, string> {
  // Media file j belongs to note j; names are known without generating bytes.
  const refs = new Map<number, string>();
  for (let j = 0; j < spec.media; j += 1) {
    refs.set(j, j % 10 === 9 ? `snd-${pad(j)}.mp3` : `img-${pad(j)}.png`);
  }
  return refs;
}

function sample(
  list: MediaSample[],
  spec: PackageSpec,
  j: number,
  file: MediaFile,
  sha256: string,
): void {
  const wanted = new Set([0, Math.floor(spec.media / 2), spec.media - 1, 9]);
  if (wanted.has(j) && file.referenced) {
    list.push({ name: file.name, sha256, mime: file.mime, size: file.data.length });
  }
}

/** Build an Anki `.apkg` in a fresh temp dir (`modern` is what current Anki exports by default). */
export function buildApkg(spec: PackageSpec, layout: ApkgLayout = 'legacy'): PackageInfo {
  if (spec.notes < spec.media) {
    throw new Error('notes must be at least media');
  }
  const dir = mkdtempSync(join(tmpdir(), 'srep-large-apkg-'));
  const path = join(dir, 'large-package.apkg');
  const p = plan(spec);
  const refs = referencedMedia(spec);
  const dbFile = join(dir, 'collection.anki2');
  buildAnkiDb(spec, p, refs, dbFile, layout);

  const modern = layout === 'modern';
  const zip = new StoredZip(path);
  const dbBytes = readFileSync(dbFile);
  rmSync(dbFile);
  if (modern) {
    zip.add('meta', pbVarint(1, 3));
    zip.add('collection.anki21b', zstdCompressSync(dbBytes));
  } else {
    zip.add('collection.anki2', dbBytes);
  }
  const map: Record<string, string> = {};
  const names: Buffer[] = [];
  const samples: MediaSample[] = [];
  let n = 0;
  let j = 0;
  for (const file of mediaFiles(spec, 275)) {
    map[String(n)] = file.name;
    names.push(pbBytes(1, pbBytes(1, file.name)));
    zip.add(String(n), modern ? zstdCompressSync(file.data) : file.data);
    if (file.mime !== 'text/html') {
      sample(samples, spec, j, file, createHash('sha256').update(file.data).digest('hex'));
      j += 1;
    }
    n += 1;
  }
  zip.add(
    'media',
    modern ? zstdCompressSync(Buffer.concat(names)) : Buffer.from(JSON.stringify(map)),
  );
  const bytes = zip.finish();
  return {
    path,
    bytes,
    counts: p.expected,
    search: (i) => `${notePrefix(spec)}-q-${pad(i)}`,
    samples,
    skippedMedia: HTML_ENTRIES,
    dispose: () => rmSync(dir, { recursive: true, force: true }),
  };
}

// --------------------------------------------------------------------- native

function uuid(seed: string, kind: string, n: number): string {
  const h = createHash('sha256').update(`${seed}:${kind}:${n}`).digest('hex');
  const variant = ((parseInt(h.slice(16, 17), 16) & 0x3) | 0x8).toString(16);
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-${variant}${h.slice(17, 20)}-${h.slice(20, 32)}`;
}

/** Build an srep native archive (`manifest.json`, JSON tables, `media/<sha256>`). */
export function buildNative(spec: PackageSpec): PackageInfo {
  if (spec.notes < spec.media) {
    throw new Error('notes must be at least media');
  }
  const dir = mkdtempSync(join(tmpdir(), 'srep-large-native-'));
  const path = join(dir, 'large-native.zip');
  const p = plan(spec);
  const zip = new StoredZip(path);

  const media: { id: string; sha256: string; mime: string; size: number; originalName: string }[] =
    [];
  const refSha = new Map<number, string>();
  const refName = new Map<number, string>();
  const samples: MediaSample[] = [];
  let j = 0;
  for (const file of mediaFiles(spec, 630)) {
    if (file.mime === 'text/html' || !file.referenced) {
      continue;
    }
    const sha256 = createHash('sha256').update(file.data).digest('hex');
    zip.add(`media/${sha256}`, file.data);
    media.push({
      id: uuid(spec.seed, 'media', j),
      sha256,
      mime: file.mime,
      size: file.data.length,
      originalName: file.name,
    });
    refSha.set(j, sha256);
    refName.set(j, file.name);
    sample(samples, spec, j, file, sha256);
    j += 1;
  }

  const presetId = uuid(spec.seed, 'preset', 0);
  const basicId = uuid(spec.seed, 'nt', 1);
  const clozeId = uuid(spec.seed, 'nt', 2);
  const basicTpl = uuid(spec.seed, 'tpl', 1);
  const clozeTpl = uuid(spec.seed, 'tpl', 2);
  const deckIds = new Map<string, string>();
  const decks: unknown[] = [];
  const deckFor = (path: string): string => {
    const known = deckIds.get(path);
    if (known) {
      return known;
    }
    const parts = path.split('::');
    const parent = parts.length > 1 ? deckFor(parts.slice(0, -1).join('::')) : null;
    const id = uuid(spec.seed, 'deck', deckIds.size);
    deckIds.set(path, id);
    decks.push({
      id,
      parentId: parent,
      name: parts[parts.length - 1],
      path,
      presetId,
      description: '',
      archivedAt: null,
    });
    return id;
  };
  p.deckPaths.forEach((d) => deckFor(d));

  const notes: unknown[] = [];
  const cards: unknown[] = [];
  const reviews: unknown[] = [];
  let cardN = 0;
  let position = 0;
  for (let i = 0; i < spec.notes; i += 1) {
    const text = noteText(spec, i);
    const sha = refSha.get(i);
    const name = refName.get(i);
    const ref = sha && name ? mediaReference(name).replace(name, `{{media:${sha}}}`) : '';
    const cloze = i % 10 === 9;
    const noteId = uuid(spec.seed, 'note', i);
    notes.push({
      id: noteId,
      noteTypeId: cloze ? clozeId : basicId,
      guid: `${spec.seed}-g${pad(i)}`,
      fields: cloze
        ? [`{{c1::${text.front}}} and {{c2::${text.back}}}`, ref]
        : [text.front, `${text.back} ${ref}`.trim()],
      createdAt: NOTE_ID_BASE + i,
      updatedAt: NOTE_ID_BASE + i,
      checksum: String(i),
      deletedAt: null,
      tags: ['large', `s${i % SECTIONS}`],
    });
    const deckId = deckIds.get(p.deckPaths[p.noteDeck[i] ?? 0] ?? '') ?? null;
    for (const ordinal of cloze ? [0, 1] : [0]) {
      cardN += 1;
      const review = p.reviewCard(i);
      const cardId = uuid(spec.seed, 'card', cardN);
      const now = 1_800_000_000_000;
      cards.push({
        id: cardId,
        noteId,
        templateId: cloze ? clozeTpl : basicTpl,
        ordinal,
        deckId,
        state: review ? 'review' : 'new',
        due: review ? now + (i % 50) * 86_400_000 : now,
        stability: review ? 12 : 0,
        difficulty: review ? 5 : 0,
        lastReview: review ? now - 5 * 86_400_000 : null,
        reps: review ? 3 : 0,
        lapses: 0,
        position: position,
        buriedUntil: null,
        flags: 0,
        schedState: review ? 'review' : 'new',
        learningStep: 0,
      });
      position += 1;
      if (review) {
        for (let r = 0; r < 3; r += 1) {
          reviews.push({
            id: uuid(spec.seed, 'review', reviews.length),
            cardId,
            reviewedAt: now - (20 - r * 5) * 86_400_000,
            rating: 3,
            stateBefore: r === 0 ? 'new' : 'review',
            dueBefore: now - (20 - r * 5) * 86_400_000,
            stabilityBefore: r === 0 ? 0 : 3 * r,
            difficultyBefore: r === 0 ? 0 : 5,
            lastReviewBefore: r === 0 ? null : now - (25 - r * 5) * 86_400_000,
            repsBefore: r,
            lapsesBefore: 0,
            stepBefore: 0,
            elapsedMs: 4000,
            intervalAfter: 14_400,
            buriedSiblingIds: [],
          });
        }
      }
    }
  }

  const table = (name: string, value: unknown): void =>
    zip.add(name, Buffer.from(JSON.stringify(value)));
  table('presets.json', [
    {
      id: presetId,
      name: `Large native preset ${spec.seed}`,
      newPerDay: 20,
      reviewsPerDay: 200,
      desiredRetention: 0.9,
      learningSteps: [1, 10],
      relearningSteps: [10],
      maxInterval: 36500,
      fsrsParams: null,
      burySiblings: false,
      newOrder: 'added',
    },
  ]);
  table('note_types.json', [
    {
      id: basicId,
      name: `Large native Basic ${spec.seed}`,
      fields: ['Front', 'Back'],
      cssClass: 'basic',
      sortFieldIdx: 0,
      templates: [
        {
          id: basicTpl,
          noteTypeId: basicId,
          name: 'Card 1',
          ordinal: 0,
          frontTpl: '{{Front}}',
          backTpl: '{{Front}}<hr id=answer>{{Back}}',
        },
      ],
    },
    {
      id: clozeId,
      name: `Large native Cloze ${spec.seed}`,
      fields: ['Text', 'Back Extra'],
      cssClass: 'cloze',
      sortFieldIdx: 0,
      templates: [
        {
          id: clozeTpl,
          noteTypeId: clozeId,
          name: 'Cloze',
          ordinal: 0,
          frontTpl: '{{cloze:Text}}',
          backTpl: '{{cloze:Text}}<br>{{Back Extra}}',
        },
      ],
    },
  ]);
  table('decks.json', decks);
  table('notes.json', notes);
  table('cards.json', cards);
  table('review_log.json', reviews);
  table('media.json', media);
  table('manifest.json', {
    format: 'srep-native',
    version: 1,
    exportedAt: 1_800_000_000_000,
    sourceDialect: 'sqlite',
    counts: {
      presets: 1,
      noteTypes: 2,
      decks: decks.length,
      notes: notes.length,
      cards: cards.length,
      reviews: reviews.length,
      media: media.length,
    },
    missingMedia: [],
  });
  const bytes = zip.finish();
  return {
    path,
    bytes,
    counts: { ...p.expected, cards: cards.length, reviews: reviews.length },
    search: (i) => `${notePrefix(spec)}-q-${pad(i)}`,
    samples,
    skippedMedia: 0,
    dispose: () => rmSync(dir, { recursive: true, force: true }),
  };
}
