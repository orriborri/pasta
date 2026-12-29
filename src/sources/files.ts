import { readdir, readFile, stat } from 'node:fs/promises';
import { extname, join, relative, sep } from 'node:path';
import { unzipSync } from 'fflate';
import { NOTES_MARKER } from '../notes.ts';
import type { FetchResult, NewItem } from '../store.ts';
import { errorText } from './http.ts';

const TEXT = new Set(['.txt', '.md', '.markdown', '.csv', '.json', '.yaml', '.yml', '.org', '.html', '.htm']);
/** Haiku reads these itself. */
export const MEDIA_TYPES: Record<string, string> = {
  '.pdf': 'application/pdf',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.png': 'image/png',
  '.webp': 'image/webp',
};
const OFFICE = new Set(['.docx', '.xlsx', '.pptx']);
const MAX_BYTES = 20_000_000;
/** The API takes images up to 5 MB after they grow by a third in transit. */
const MAX_IMAGE_BYTES = 3_700_000;
const MAX_UNZIPPED = 100_000_000;

/** Files on the NAS. Originals are only ever read. */
export class Files {
  private root: string;

  constructor(root: string) {
    this.root = root;
  }

  async count(): Promise<number> {
    return (await this.walk([])).length;
  }

  private async walk(warnings: string[], dir = this.root): Promise<string[]> {
    let entries;
    try {
      entries = await readdir(dir, { withFileTypes: true });
    } catch (error) {
      if (dir === this.root) throw error;
      warnings.push(errorText(error));
      return [];
    }
    if (entries.some((entry) => entry.name === NOTES_MARKER)) return [];
    const paths: string[] = [];
    for (const entry of entries) {
      // Hidden files, Synology's @eaDir and #recycle, and Office lock files.
      if (/^([.@#]|~\$)/.test(entry.name)) continue;
      const path = join(dir, entry.name);
      if (entry.isDirectory()) paths.push(...(await this.walk(warnings, path)));
      else if (entry.isFile()) paths.push(path);
    }
    return paths;
  }

  /** New and changed files. `known` maps item IDs to saved versions. */
  async fetch(known: Map<string, string>): Promise<FetchResult> {
    const warnings: string[] = [];
    const paths = await this.walk(warnings);
    if (paths.length === 0 && known.size > 0) {
      throw new Error(`${this.root} is empty. Is the folder mounted? Nothing was removed.`);
    }
    const items: NewItem[] = [];
    const present = new Set<string>();
    for (const path of paths) {
      const name = relative(this.root, path).split(sep).join('/');
      const id = `files-${name}`;
      present.add(id);
      try {
        const info = await stat(path);
        const version = `${info.size}:${Math.round(info.mtimeMs)}`;
        if (known.get(id) === version) continue;
        items.push({
          id,
          source: 'files',
          title: name,
          author: '',
          url: '',
          createdAt: info.mtime,
          version,
          ...(await content(path, info.size)),
        });
      } catch (error) {
        warnings.push(`${name}: ${errorText(error)}`);
      }
    }
    // After a folder that could not be opened, a missing file may still exist.
    const gone = warnings.length === 0 ? [...known.keys()].filter((id) => !present.has(id)) : [];
    return { items, gone, warnings };
  }
}

async function content(
  path: string,
  size: number,
): Promise<Pick<NewItem, 'body' | 'read' | 'filePath'>> {
  const kind = extname(path).toLowerCase();
  const nameOnly = (reason: string) => ({ body: `[only the file name is searchable: ${reason}]`, read: false });
  if (size === 0) return nameOnly('the file is empty');
  if (size > MAX_BYTES) return nameOnly('the file is over 20 MB');
  if (MEDIA_TYPES[kind]) {
    if (kind !== '.pdf' && size > MAX_IMAGE_BYTES) return nameOnly('the image is too large');
    return { body: '', read: true, filePath: path };
  }
  if (TEXT.has(kind)) return { body: await readFile(path, 'utf8'), read: true };
  if (OFFICE.has(kind)) {
    try {
      const body = officeText(await readFile(path), kind);
      return body.trim() ? { body, read: true } : nameOnly('no text found');
    } catch (error) {
      return nameOnly(errorText(error));
    }
  }
  return nameOnly('this file type is not supported');
}

/** The text of a Word, Excel or PowerPoint file, which are all zipped XML. */
export function officeText(bytes: Uint8Array, kind: string): string {
  let total = 0;
  const parts = unzipSync(bytes, {
    filter: (file) => {
      const wanted =
        /^word\/(document|footnotes)\.xml$|^ppt\/slides\/slide\d+\.xml$|^xl\/(sharedStrings|worksheets\/sheet\d+)\.xml$/.test(
          file.name,
        );
      if (wanted) total += file.originalSize;
      if (total > MAX_UNZIPPED) throw new Error('the document is too large when unpacked');
      return wanted;
    },
  });
  const read = (name: string) => new TextDecoder().decode(parts[name] ?? new Uint8Array());
  const names = Object.keys(parts).sort((a, b) => a.localeCompare(b, 'en', { numeric: true }));
  if (kind !== '.xlsx') {
    return names
      .map((name) => plain(read(name).replace(/<\/(w|a):p>|<w:br\/>/g, '\n').replace(/<w:tab\/>/g, '\t')))
      .join('\n\n');
  }
  const shared = [...read('xl/sharedStrings.xml').matchAll(/<si>(.*?)<\/si>/gs)].map((m) => plain(m[1]!));
  return names
    .filter((name) => name.includes('worksheets'))
    .map((name) =>
      [...read(name).matchAll(/<row\b[^>]*>(.*?)<\/row>/gs)]
        .map((row) =>
          [...row[1]!.matchAll(/<c\b([^>]*?)(?:\/>|>(.*?)<\/c>)/gs)]
            .map(([, attributes = '', cell = '']) => {
              const value = plain(/<v>(.*?)<\/v>|<is>(.*?)<\/is>/s.exec(cell)?.[0] ?? '');
              return /t="s"/.test(attributes) ? (shared[Number(value)] ?? '') : value;
            })
            .join('\t'),
        )
        .join('\n'),
    )
    .join('\n\n');
}

const plain = (xml: string) =>
  xml
    .replace(/<[^>]+>/g, '')
    .replaceAll('&lt;', '<')
    .replaceAll('&gt;', '>')
    .replaceAll('&quot;', '"')
    .replaceAll('&apos;', "'")
    .replaceAll('&amp;', '&');
