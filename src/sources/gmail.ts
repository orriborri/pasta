import { ImapFlow } from 'imapflow';
import { simpleParser } from 'mailparser';
import { daysAgo, type FetchResult, type NewItem } from '../store.ts';
import { htmlText } from './html.ts';
import { errorText } from './http.ts';

const MAX_MESSAGE_BYTES = 15_000_000;
/** The rest follows in the next sync. */
const MAX_PER_FETCH = 300;
const NOT_NOISE = '-category:promotions -category:social';

export interface MailServer {
  host: string;
  port: number;
  secure: boolean;
}

export class Gmail {
  private user: string;
  private password: string;
  private lookbackDays: number;
  private server: MailServer;

  constructor(
    user: string,
    password: string,
    lookbackDays: number,
    server: MailServer = { host: 'imap.gmail.com', port: 993, secure: true },
  ) {
    this.user = user;
    this.password = password;
    this.lookbackDays = lookbackDays;
    this.server = server;
  }

  /** Opens the inbox read-only, so nothing is ever marked as read or moved. */
  private async withInbox<T>(work: (client: ImapFlow) => Promise<T>): Promise<T> {
    const client = new ImapFlow({
      ...this.server,
      auth: { user: this.user, pass: this.password },
      logger: false,
    });
    // Without a listener, a dropped connection would stop the whole process.
    client.on('error', () => {});
    try {
      await client.connect();
      await client.mailboxOpen('INBOX', { readOnly: true });
      return await work(client);
    } catch (error) {
      const failure = error as { authenticationFailed?: boolean; responseText?: string };
      if (failure.authenticationFailed) {
        throw new Error('Gmail refused the login. Use an app password, not the normal password.');
      }
      throw new Error(`Gmail: ${failure.responseText ?? errorText(error)}`);
    } finally {
      client.close();
    }
  }

  async whoAmI() {
    return this.withInbox(async (client) =>
      client.mailbox ? `${this.user}, ${client.mailbox.exists} messages in the inbox` : this.user,
    );
  }

  /** New messages in the inbox. The cursor is the last message number seen. */
  async fetch(cursor: string | undefined): Promise<FetchResult> {
    return this.withInbox(async (client) => {
      if (!client.mailbox) throw new Error('inbox is not open');
      const validity = String(client.mailbox.uidValidity);
      const saved = cursor ? (JSON.parse(cursor) as { validity: string; uid: number }) : undefined;
      // Gmail may renumber the inbox. Then start over; known messages are skipped by their ID.
      const lastUid = saved?.validity === validity ? saved.uid : undefined;
      const isGmail = client.capabilities.has('X-GM-EXT-1');
      const found = await client.search(
        {
          ...(lastUid === undefined
            ? { since: daysAgo(this.lookbackDays) }
            : { uid: `${lastUid + 1}:*` }),
          ...(isGmail && { gmraw: NOT_NOISE }),
        },
        { uid: true },
      );
      if (!found) throw new Error('search failed');
      const top = client.mailbox.uidNext - 1;
      const uids = found
        // "5:*" also returns the last message when it is older than 5.
        .filter((uid) => uid > (lastUid ?? 0) && uid <= top)
        .sort((a, b) => a - b);
      const batch = uids.slice(0, MAX_PER_FETCH);
      const items: NewItem[] = [];
      for (const uid of batch) {
        const item = await this.message(client, uid, validity);
        if (item) items.push(item);
      }
      const uid = batch.length < uids.length ? batch.at(-1)! : Math.max(top, lastUid ?? 0);
      return { items, cursor: JSON.stringify({ validity, uid }) };
    });
  }

  private async message(client: ImapFlow, uid: number, validity: string): Promise<NewItem | null> {
    const info = await client.fetchOne(
      String(uid),
      { size: true, envelope: true, internalDate: true },
      { uid: true },
    );
    if (!info) return null;
    let text = '';
    if ((info.size ?? 0) <= MAX_MESSAGE_BYTES) {
      const full = await client.fetchOne(String(uid), { source: true }, { uid: true });
      if (full && full.source) {
        text = await mailText(full.source);
      }
    } else {
      text = '[message is too large to read]';
    }
    const from = info.envelope?.from?.[0];
    const messageId = info.envelope?.messageId?.replace(/[<>]/g, '') ?? '';
    const received = info.internalDate ? new Date(info.internalDate) : new Date();
    return {
      id: `gmail-${messageId || `${validity}-${uid}`}`,
      source: 'gmail',
      title: info.envelope?.subject ?? '(no subject)',
      body: text,
      author: from ? `${from.name ?? ''} <${from.address ?? ''}>`.trim() : '',
      url: messageId
        ? `https://mail.google.com/mail/?authuser=${encodeURIComponent(this.user)}#search/rfc822msgid:${encodeURIComponent(messageId)}`
        : '',
      createdAt: received,
      version: '1',
      read: true,
    };
  }
}

/** The readable text of a raw mail, followed by the names of its attachments. */
export async function mailText(source: Buffer): Promise<string> {
  const mail = await simpleParser(source);
  const attachments = mail.attachments
    .filter((file) => file.filename)
    .map((file) => `[attachment: ${file.filename}]`);
  // Many mails have only an HTML version.
  return [mail.text?.trim() || htmlText(mail.html || ''), attachments.join('\n')].filter(Boolean).join('\n\n');
}
