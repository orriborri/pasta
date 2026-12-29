const NEW_LINE = /^<\/?(p|div|br|tr|li|h[1-6]|table|ul|ol|blockquote|section|article)\b/i;
const HIDDEN = /^<(style|script|head|title)\b/i;
const ENTITIES: Record<string, string> = {
  amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ', euro: '€', ndash: '–', mdash: '—',
  auml: 'ä', ouml: 'ö', aring: 'å', Auml: 'Ä', Ouml: 'Ö', Aring: 'Å', eacute: 'é', hellip: '…',
  rsquo: '’', lsquo: '‘', rdquo: '”', ldquo: '“', zwnj: '', shy: '',
};

function entity(whole: string, name: string): string {
  if (!name.startsWith('#')) return ENTITIES[name] ?? whole;
  const code = /^#x/i.test(name) ? parseInt(name.slice(2), 16) : Number(name.slice(1));
  return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : whole;
}

/** The readable text of an HTML mail. Reads the input once, so a hostile mail can't make it slow. */
export function htmlText(html: string): string {
  let text = '';
  let hidden = '';
  for (const part of html.replace(/<!--/g, '<').split(/(<[^<>]*>)/)) {
    if (hidden) {
      if (part.toLowerCase().startsWith(`</${hidden}`)) hidden = '';
    } else if (/^<[^<>]*>$/.test(part)) {
      hidden = part.endsWith('/>') ? '' : (HIDDEN.exec(part)?.[1]?.toLowerCase() ?? '');
      if (NEW_LINE.test(part)) text += '\n';
      else if (/^<\/?t[dh]\b/i.test(part)) text += ' ';
    } else {
      text += part.replace(/\s+/g, ' ');
    }
  }
  return text
    .replace(/&(#?\w{1,10});/g, entity)
    .split('\n')
    .map((line) => line.replace(/ {2,}/g, ' ').trim())
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}
