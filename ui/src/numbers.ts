// Numbers as the server writes them. Times are nanoseconds since 1970, and K can grow past what
// a JavaScript number holds exactly: a whole number too large for one is read as BigInt, and
// everything else stays a number. This module holds no browser code, so a test in Node reads
// with it too.

/** A JSON number's text as a number, or as a BigInt when it is a whole number a number would round. */
export function readNumber(text: string): number | bigint {
  // Fast path: any number shorter than 16 characters is always representable as a JS number.
  if (text.length < 16) return Number(text);
  if (/^-?\d+$/.test(text)) {
    const n = Number(text);
    return Number.isSafeInteger(n) ? n : BigInt(text);
  }
  return Number(text);
}

/** A time or a count as BigInt, whichever way it was read. */
export function big(n: number | bigint): bigint {
  return typeof n === "bigint" ? n : BigInt(n);
}
