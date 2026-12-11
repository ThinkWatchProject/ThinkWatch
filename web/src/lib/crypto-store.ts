/** Keep the browser's non-extractable request-signing key in IndexedDB. */
const DB_NAME = 'thinkwatch-keys';
const STORE_NAME = 'signing';
const CURRENT_KEY = 'current';
const PENDING_SSO_KEY = 'pending-sso';
const SSO_ATTEMPT = 'thinkwatch_sso_attempt';

export interface BrowserSessionInfo {
  id: string;
  expires_at: number;
  revision: string;
}

interface SigningKeyPair {
  privateKey: CryptoKey;
  publicJwk: JsonWebKey;
}

interface StoredEntry extends SigningKeyPair {
  session?: BrowserSessionInfo;
}

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DB_NAME, 3);
    req.onupgradeneeded = () => {
      if (!req.result.objectStoreNames.contains(STORE_NAME)) {
        req.result.createObjectStore(STORE_NAME);
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function readKey(id: string): Promise<StoredEntry | undefined> {
  const db = await openDb();
  const tx = db.transaction(STORE_NAME, 'readonly');
  db.close();
  return new Promise((resolve, reject) => {
    const req = tx.objectStore(STORE_NAME).get(id);
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function writeKeys(update: (store: IDBObjectStore) => void): Promise<void> {
  const db = await openDb();
  const tx = db.transaction(STORE_NAME, 'readwrite');
  db.close();
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onabort = () => reject(tx.error);
    update(tx.objectStore(STORE_NAME));
  });
}

export async function generateKeyPair(): Promise<SigningKeyPair> {
  const pair = await crypto.subtle.generateKey(
    { name: 'ECDSA', namedCurve: 'P-256' },
    false,
    ['sign', 'verify'],
  );
  return {
    privateKey: pair.privateKey,
    publicJwk: await crypto.subtle.exportKey('jwk', pair.publicKey),
  };
}

export async function saveSigningKey(pair: SigningKeyPair, session?: BrowserSessionInfo): Promise<void> {
  await writeKeys(store => store.put({ ...pair, session }, CURRENT_KEY));
}

export async function generateAndStoreKeyPair(): Promise<JsonWebKey> {
  const pair = await generateKeyPair();
  await saveSigningKey(pair);
  return pair.publicJwk;
}

export async function getSigningEntry(): Promise<StoredEntry | undefined> {
  if (typeof indexedDB === 'undefined') return undefined;
  return readKey(CURRENT_KEY);
}

export async function updateBrowserSession(previous: BrowserSessionInfo, session: BrowserSessionInfo): Promise<void> {
  await writeKeys(store => {
    const entry = store.get(CURRENT_KEY);
    entry.onsuccess = () => {
      const current: StoredEntry | undefined = entry.result;
      if (current?.session?.id === previous.id && current.session.revision === previous.revision) {
        store.put({ ...current, session }, CURRENT_KEY);
      }
    };
  });
}

export async function prepareSsoKey(): Promise<JsonWebKey> {
  const pair = await generateKeyPair();
  const attempt = crypto.randomUUID();
  await writeKeys(store => store.put({ ...pair, attempt }, PENDING_SSO_KEY));
  sessionStorage.setItem(SSO_ATTEMPT, attempt);
  return pair.publicJwk;
}

export async function activateSsoKey(session: BrowserSessionInfo): Promise<void> {
  const attempt = sessionStorage.getItem(SSO_ATTEMPT);
  await writeKeys(store => {
    const pending = store.get(PENDING_SSO_KEY);
    pending.onsuccess = () => {
      const entry: (StoredEntry & { attempt: string }) | undefined = pending.result;
      if (attempt && entry?.attempt === attempt) {
        const { privateKey, publicJwk } = entry;
        store.put({ privateKey, publicJwk, session }, CURRENT_KEY);
        store.delete(PENDING_SSO_KEY);
      }
    };
  });
  sessionStorage.removeItem(SSO_ATTEMPT);
  if ((await getSigningEntry())?.session?.id !== session.id) {
    throw new Error('The browser signing key is missing. Start sign-in again.');
  }
}

export async function clearSigningKey(sessionId?: string): Promise<void> {
  try {
    await writeKeys(store => {
      if (sessionId === undefined) {
        store.delete(CURRENT_KEY);
        return;
      }
      const entry = store.get(CURRENT_KEY);
      entry.onsuccess = () => {
        if ((entry.result as StoredEntry | undefined)?.session?.id === sessionId) {
          store.delete(CURRENT_KEY);
        }
      };
    });
    localStorage.removeItem('thinkwatch_keypair_last_registered_ms');
  } catch {
    // Storage may be unavailable when the browser is clearing site data.
  }
}
