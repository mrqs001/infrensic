// Talking to the server. The token comes in the address's fragment, once, from `infr-server
// ui-link`. It is taken out of the address and out of history at once and kept in this
// module's memory only, so a reload, a new tab or a copied address carries no token.

import { parse } from "lossless-json";
import { big, readNumber } from "./numbers";

export { big };

let token: string | null = null;
const listeners = new Set<() => void>();

/** Takes the token from the address, if it is there, and removes it. Returns whether the page has one. */
export function takeToken(): boolean {
  const fragment = new URLSearchParams(window.location.hash.slice(1));
  const given = fragment.get("token");
  if (given) {
    token = given;
    // The same entry, without the fragment: nothing in history keeps the token.
    window.history.replaceState(null, "", window.location.pathname + window.location.search);
    listeners.forEach((l) => l());
  }
  return token !== null;
}

export function hasToken(): boolean {
  return token !== null;
}

/** A token given another way than the address: from a link pasted into the page. Never written to the address. */
export function giveToken(given: string) {
  token = given;
  listeners.forEach((l) => l());
}

/** The token in a link ui-link printed, if it holds one. */
export function tokenOf(link: string): string | null {
  const hash = link.indexOf("#");
  return hash < 0 ? null : new URLSearchParams(link.slice(hash + 1)).get("token");
}

// The link opened again in a tab that has the page: only the fragment changes, and the page does not start again.
// A test in Node reads modules that ask through this one (dash/draft.ts), and has no window.
if (typeof window !== "undefined") window.addEventListener("hashchange", () => takeToken());

/** Calls back when the page is given a token after it started. Returns how to stop. */
export function onToken(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export class ApiError extends Error {
  constructor(public status: number, message: string) {
    super(message);
  }
}

type Scalar = string | number | bigint | undefined | null;

/** A question's values. A list is a key given once for each value, in order: `where`, `or`, `by` and `agg` are. */
export type Query = Record<string, Scalar | readonly Scalar[]>;

/** The query string of a question, every value of a list under its key, in the order given. */
export function encode(query: Query): string {
  const params = new URLSearchParams();
  for (const [name, value] of Object.entries(query)) {
    for (const one of Array.isArray(value) ? value : [value]) {
      if (one !== undefined && one !== null) params.append(name, String(one));
    }
  }
  return params.toString();
}

/** What the server sent back: its status, the version in its ETag, its text as sent, and the text read without losing a number. */
export interface Sent {
  status: number;
  /** The version an `ETag: "N"` names, when the answer has one. */
  etag: bigint | null;
  text: string;
  /** The text read as JSON, a whole number too large for a JavaScript number as BigInt (numbers.ts); null when it is not JSON. */
  body: unknown;
}

export interface Init {
  method?: "GET" | "PUT" | "POST" | "DELETE";
  /** A document's text, sent as it is, byte for byte. */
  body?: string;
  /** The version a change was made from: `If-Match: "N"`. */
  ifMatch?: bigint;
  /** `If-None-Match: *`: make a document that is not there. */
  ifNoneMatch?: "*";
}

/**
 * The page's one transport: a complete same-origin `/v1/` request, with the token, an abort
 * signal and no cache. It never throws on an HTTP status: the status is in what it gives back.
 * It rejects only when no answer came: the network failed, or the signal cancelled it (an
 * AbortError, which is not a problem to show).
 */
export async function ask(url: string, init: Init = {}, signal?: AbortSignal): Promise<Sent> {
  if (!url.startsWith("/v1/")) throw new Error(`the page asks only the server's /v1/ routes, not ${url.slice(0, 60)}`);
  const headers: Record<string, string> = { Authorization: `Bearer ${token ?? ""}` };
  if (init.body !== undefined) headers["Content-Type"] = "application/json";
  if (init.ifMatch !== undefined) headers["If-Match"] = `"${init.ifMatch}"`;
  if (init.ifNoneMatch !== undefined) headers["If-None-Match"] = init.ifNoneMatch;
  const response = await fetch(url, { method: init.method ?? "GET", headers, body: init.body, referrerPolicy: "no-referrer", cache: "no-store", credentials: "omit", signal });
  const text = await response.text();
  let body: unknown = null;
  try {
    // Whole numbers too large for a JavaScript number are read as BigInt (numbers.ts).
    body = parse(text, undefined, readNumber);
  } catch {
    body = null;
  }
  const tag = /^"(\d{1,20})"$/.exec(response.headers.get("ETag") ?? "");
  return { status: response.status, etag: tag ? BigInt(tag[1]) : null, text, body };
}

/** A path and its values, as one request. */
export function send(method: "GET" | "PUT" | "POST" | "DELETE", path: string, query: Query = {}, init: Omit<Init, "method"> = {}, signal?: AbortSignal): Promise<Sent> {
  const search = encode(query);
  return ask(search === "" ? path : `${path}?${search}`, { ...init, method }, signal);
}

/** Why the server refused, in its own words: its `error`, or its status when it gave none. */
export function refusal(sent: Sent): string {
  const why = (sent.body as { error?: unknown } | null)?.error;
  return typeof why === "string" ? why : `the server answered ${sent.status}`;
}

/** Asks the API. A question cancelled by its signal rejects with an AbortError, which is not a problem to show. */
export async function get<T>(path: string, query: Query = {}, signal?: AbortSignal): Promise<T> {
  const sent = await ask(`${path}?${encode(query)}`, {}, signal);
  if (sent.status < 200 || sent.status > 299) throw new ApiError(sent.status, refusal(sent));
  return sent.body as T;
}

/** Whether a failure is only a question cancelled because a newer one replaced it. */
export function cancelled(e: unknown): boolean {
  return e instanceof DOMException && e.name === "AbortError";
}
