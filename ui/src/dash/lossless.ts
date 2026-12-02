// A document's text as a tree whose numbers are kept as they were written, and whose objects
// keep their members in the order written. The editor changes one value of the tree and writes
// it back: every number it did not touch is the text it was, `0.0`, `1e0` and `9007199254740993`
// among them, and every object's members are where they were, `{"10": …, "2": …}` among them,
// which a JavaScript object's own key order would put "2" first. What a renderer reads is the
// tree's view, with numbers as numbers.

import { LosslessNumber, isLosslessNumber, parse } from "lossless-json";
import type { Problem } from "./document";
import { readNumber } from "../numbers";

export type Tree = null | boolean | string | LosslessNumber | Tree[] | { [key: string]: Tree };

const isList = (t: Tree): t is Tree[] => Array.isArray(t);
const isMap = (t: Tree): t is { [key: string]: Tree } => typeof t === "object" && t !== null && !Array.isArray(t) && !isLosslessNumber(t);

/** Sets a key as an own property, whatever its name: `__proto__` is a key like any other. */
function put<T>(map: Record<string, T>, key: string, value: T) {
  Object.defineProperty(map, key, { value, writable: true, enumerable: true, configurable: true });
}

/**
 * Each object's members in the order they were written, for the objects of a tree read from a
 * text or made by setAt; one not here (made by hand, as `{ id, kind }`) is in its own key order.
 */
const written = new WeakMap<object, readonly string[]>();

/** An object of a tree's keys, in the order it was written. */
function keysIn(map: { [key: string]: Tree }): readonly string[] {
  const order = written.get(map);
  const own = Object.keys(map);
  return order !== undefined && order.length === own.length && order.every((k) => Object.prototype.hasOwnProperty.call(map, k)) ? order : own;
}

class Twice extends Error {
  constructor(public key: string) {
    super(key);
  }
}

/**
 * Of a text that is JSON: each object's keys in the order written, the objects in the order they
 * open; or the first key given twice in one object, as the key reads (`"a"` and `"a"` are one key).
 */
function membersOf(text: string): { objects: string[][] } | { twice: string } {
  const objects: string[][] = [];
  // Each open object's keys, as a set and in order; null for an open list.
  const open: ({ seen: Set<string>; keys: string[] } | null)[] = [];
  let key = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"') {
      let j = i + 1;
      while (text[j] !== '"') j += text[j] === "\\" ? 2 : 1;
      const object = open[open.length - 1];
      if (key && object) {
        const name = JSON.parse(text.slice(i, j + 1)) as string;
        if (object.seen.has(name)) return { twice: name };
        object.seen.add(name);
        object.keys.push(name);
        key = false;
      }
      i = j;
    } else if (c === "{") {
      const keys: string[] = [];
      objects.push(keys);
      open.push({ seen: new Set(), keys });
      key = true;
    } else if (c === "[") {
      open.push(null);
      key = false;
    } else if (c === "}" || c === "]") open.pop();
    else if (c === ",") key = (open[open.length - 1] ?? null) !== null;
  }
  return { objects };
}

/** Gives each object of a tree, in the order its text opens them, the order of its keys there. */
function keepOrder(tree: Tree, objects: string[][]) {
  let next = 0;
  const visit = (node: Tree) => {
    if (isList(node)) node.forEach(visit);
    else if (isMap(node)) {
      const keys = objects[next++];
      written.set(node, keys);
      for (const k of keys) visit(node[k]);
    }
  };
  visit(tree);
}

/** A text's tree, or why it has none: not JSON, or a key given twice, which the server refuses too. */
export function parseTree(text: string): { tree: Tree } | { problem: Problem } {
  try {
    const twice = ({ key }: { key: string }) => {
      throw new Twice(key);
    };
    const tree = parse(text, null, { onDuplicateKey: twice }) as Tree;
    // The parser says a key given twice only when its values differ; the server refuses every one.
    const members = membersOf(text);
    if ("twice" in members) throw new Twice(members.twice);
    keepOrder(tree, members.objects);
    return { tree };
  } catch (e) {
    if (e instanceof Twice) return { problem: { at: "/", why: `the key ${JSON.stringify(e.key)} is given twice: give each key once` } };
    return { problem: { at: "/", why: `not JSON: ${e instanceof Error ? e.message : String(e)}` } };
  }
}

/** The tree as text: two spaces, a final newline, each number as it was written, each object's members in the order written. */
export function writeTree(tree: Tree): string {
  const write = (node: Tree, indent: string): string => {
    if (node === null || typeof node === "boolean") return String(node);
    if (typeof node === "string") return JSON.stringify(node);
    if (isLosslessNumber(node)) return node.toString();
    const inner = `${indent}  `;
    if (isList(node)) return node.length === 0 ? "[]" : `[\n${node.map((v) => `${inner}${write(v, inner)}`).join(",\n")}\n${indent}]`;
    const keys = keysIn(node);
    return keys.length === 0 ? "{}" : `{\n${keys.map((k) => `${inner}${JSON.stringify(k)}: ${write(node[k], inner)}`).join(",\n")}\n${indent}}`;
  };
  return `${write(tree, "")}\n`;
}

/** A pointer's keys, as RFC 6901 writes them: `~1` is a slash and `~0` a tilde. The root is `` or `/`. */
export function keysOf(pointer: string): string[] {
  if (pointer === "" || pointer === "/") return [];
  if (!pointer.startsWith("/")) throw new Error(`${pointer} is not a JSON pointer`);
  return pointer
    .slice(1)
    .split("/")
    .map((k) => k.replaceAll("~1", "/").replaceAll("~0", "~"));
}

function leaf(value: Tree | number): Tree {
  if (typeof value !== "number") return value;
  if (!Number.isFinite(value)) throw new Error(`${value} is not a number JSON can write`);
  return new LosslessNumber(String(value));
}

/**
 * The tree with one value set, or removed when the value is undefined. Only the lists and
 * objects on the way to it are made again: every other node is the object it was, and the tree
 * given is not changed. A new key goes last, and an index one past a list's end adds to it.
 */
export function setAt(tree: Tree, pointer: string, value: Tree | number | undefined): Tree {
  const keys = keysOf(pointer);
  if (keys.length === 0) {
    if (value === undefined) throw new Error("the whole document cannot be removed");
    return leaf(value);
  }
  const step = (node: Tree, depth: number): Tree => {
    const key = keys[depth];
    const last = depth === keys.length - 1;
    const here = `/${keys.slice(0, depth).join("/")}`;
    if (isList(node)) {
      const i = /^(0|[1-9]\d*)$/.test(key) ? Number(key) : -1;
      if (i < 0 || i > node.length || (i === node.length && (!last || value === undefined))) throw new Error(`no ${pointer} in the document: ${here} has ${node.length} items`);
      const copy = node.slice();
      if (!last) copy[i] = step(node[i], depth + 1);
      else if (value === undefined) copy.splice(i, 1);
      else copy[i] = leaf(value);
      return copy;
    }
    if (isMap(node)) {
      const has = Object.prototype.hasOwnProperty.call(node, key);
      if (!last && !has) throw new Error(`no ${pointer} in the document: ${here} has no ${key}`);
      const copy: { [key: string]: Tree } = {};
      const order: string[] = [];
      for (const k of keysIn(node)) {
        const v = node[k];
        if (k !== key) put(copy, k, v);
        else if (!last) put(copy, k, step(v, depth + 1));
        else if (value !== undefined) put(copy, k, leaf(value));
        else continue;
        order.push(k);
      }
      if (last && !has && value !== undefined) {
        put(copy, key, leaf(value));
        order.push(key);
      }
      written.set(copy, order);
      return copy;
    }
    throw new Error(`no ${pointer} in the document: ${here} is not a list or an object`);
  };
  return step(tree, 0);
}

/** A number's exact decimal value in one form: its sign, its digits without zeros at either end, and its exponent. */
function decimal(text: string): string {
  const m = /^(-?)(\d+)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/.exec(text);
  if (!m) return text;
  const [, sign, int, frac = "", exp = "0"] = m;
  let digits = (int + frac).replace(/^0+/, "");
  let exponent = BigInt(exp) - BigInt(frac.length);
  if (digits === "") return "0";
  const zeros = digits.length - digits.replace(/0+$/, "").length;
  digits = digits.slice(0, digits.length - zeros);
  exponent += BigInt(zeros);
  return `${sign}${digits}e${exponent}`;
}

/** Whether two trees hold the same values: key order is ignored, and numbers are equal by their exact decimal value. */
export function sameTree(a: Tree, b: Tree): boolean {
  if (isLosslessNumber(a) || isLosslessNumber(b)) return isLosslessNumber(a) && isLosslessNumber(b) && decimal(a.value) === decimal(b.value);
  if (isList(a) || isList(b)) return isList(a) && isList(b) && a.length === b.length && a.every((v, i) => sameTree(v, b[i]));
  if (isMap(a) || isMap(b)) {
    if (!isMap(a) || !isMap(b)) return false;
    const keys = Object.keys(a);
    return keys.length === Object.keys(b).length && keys.every((k) => Object.prototype.hasOwnProperty.call(b, k) && sameTree(a[k], b[k]));
  }
  return a === b;
}

/** What a renderer reads of a tree: its numbers as numbers, and a whole number past 2^53 as a BigInt. */
export function viewOf(tree: Tree): unknown {
  if (isLosslessNumber(tree)) return readNumber(tree.value);
  if (isList(tree)) return tree.map(viewOf);
  if (isMap(tree)) {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(tree)) put(out, k, viewOf(v));
    return out;
  }
  return tree;
}
