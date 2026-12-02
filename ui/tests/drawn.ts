// What a canvas really shows: its pixels, read back. For a canvas at a device pixel ratio of 1,
// where a CSS pixel is a canvas pixel. A chart that drew nothing, or drew in another colour,
// cannot pass a test that reads these.

import type { Locator } from "@playwright/test";

/** Every pixel of one row from `from` up to `to`, as `#rrggbb`, or `#rrggbbaa` where it is not opaque. */
async function row(canvas: Locator, y: number, from: number, to: number): Promise<string[]> {
  return canvas.evaluate(
    (element, [y, from, to]) => {
      if (!(element instanceof HTMLCanvasElement)) throw new Error("this is not a canvas");
      if (element.width !== element.clientWidth) throw new Error(`the canvas is ${element.width} px wide and shown ${element.clientWidth} px wide: its pixels are not the page's`);
      if (from < 0 || to > element.width || y < 0 || y >= element.height || from >= to) throw new Error(`(${from}..${to}, ${y}) is outside a canvas of ${element.width} by ${element.height}`);
      const context = element.getContext("2d");
      if (!context) throw new Error("the canvas has no 2d context");
      const data = context.getImageData(from, y, to - from, 1).data;
      const two = (n: number) => n.toString(16).padStart(2, "0");
      const out: string[] = [];
      for (let i = 0; i < data.length; i += 4) out.push(`#${two(data[i])}${two(data[i + 1])}${two(data[i + 2])}${data[i + 3] === 255 ? "" : two(data[i + 3])}`);
      return out;
    },
    [Math.floor(y), Math.floor(from), Math.floor(to)] as const,
  );
}

/** The colour at (x, y) of a canvas, from its own top left: `#rrggbb`, or `#rrggbbaa` where it is not opaque. */
export async function pixel(canvas: Locator, x: number, y: number): Promise<string> {
  return (await row(canvas, y, x, Math.floor(x) + 1))[0];
}

/** The runs of one colour along row y, from x = `from` up to `to`, left to right. */
export async function runs(canvas: Locator, y: number, from: number, to: number): Promise<{ colour: string; length: number }[]> {
  const out: { colour: string; length: number }[] = [];
  for (const colour of await row(canvas, y, from, to)) {
    const last = out[out.length - 1];
    if (last && last.colour === colour) last.length += 1;
    else out.push({ colour, length: 1 });
  }
  return out;
}
