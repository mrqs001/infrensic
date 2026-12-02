import { NS, fromInput, showTime, toInput } from "./time";

interface Props {
  /** The newest scan of any host, the time chosen, and the time of the map on screen. */
  latest: bigint;
  at: bigint;
  shownAt: bigint | null;
  onAt: (at: bigint | null) => void;
  /** The end of the published log, the place in it chosen, and the place of the map on screen. */
  end: bigint;
  k: bigint;
  shownK: bigint | null;
  onK: (k: bigint | null) => void;
}

const DAY_S = 86_400;

/** One line, two marks: when the map is true, above; how much of the log it is known by, below. */
export function Ruler({ latest, at, shownAt, onAt, end, k, shownK, onK }: Props) {
  const back = Number((latest - at) / NS);
  const shift = (seconds: number) => {
    const next = at + BigInt(seconds) * NS;
    onAt(next >= latest ? null : next);
  };
  return (
    <footer className="ruler">
      <div className="track true-at">
        <label htmlFor="true-at">True at</label>
        <input
          id="true-at"
          type="range"
          min={0}
          max={DAY_S}
          step={1}
          value={DAY_S - Math.min(back, DAY_S)}
          onChange={(e) => {
            const seconds = DAY_S - Number(e.target.value);
            onAt(seconds === 0 ? null : latest - BigInt(seconds) * NS);
          }}
          aria-valuetext={showTime(at)}
        />
        <output className="when" data-testid="true-at">{shownAt === null ? "" : showTime(shownAt)}</output>
        <div className="steps">
          <button type="button" onClick={() => shift(-300)}>5 min earlier</button>
          <button type="button" onClick={() => shift(-60)}>1 min earlier</button>
          <button type="button" onClick={() => shift(60)} disabled={at >= latest}>1 min later</button>
          <button type="button" onClick={() => onAt(null)} disabled={at >= latest}>Latest</button>
          <input
            type="datetime-local"
            step={1}
            aria-label="Exact time"
            value={toInput(at)}
            onChange={(e) => {
              const ns = fromInput(e.target.value);
              if (ns !== null) onAt(ns >= latest ? null : ns);
            }}
          />
        </div>
      </div>
      <div className="track known-at">
        <label htmlFor="known-at">As known at</label>
        <input
          id="known-at"
          type="range"
          min={0}
          max={Number(end)}
          step={1}
          value={Number(k)}
          onChange={(e) => {
            const next = BigInt(e.target.value);
            onK(next >= end ? null : next);
          }}
          aria-valuetext={`record ${k} of ${end} stored`}
        />
        <output className="when" data-testid="known-at">
          {shownK === null ? "" : shownK >= end ? `everything stored, ${end} records` : `the first ${shownK} of ${end} records stored`}
        </output>
        <div className="steps">
          <button type="button" onClick={() => onK(null)} disabled={k >= end}>
            Everything stored
          </button>
          <input
            type="text"
            inputMode="numeric"
            aria-label="Exact place in the log"
            value={String(k)}
            onChange={(e) => {
              // Exact, at any size: a place in the log is a 64-bit number.
              if (/^\d+$/.test(e.target.value)) {
                const next = BigInt(e.target.value);
                onK(next >= end ? null : next);
              }
            }}
          />
        </div>
      </div>
    </footer>
  );
}
