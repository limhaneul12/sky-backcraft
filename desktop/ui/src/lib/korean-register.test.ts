import { describe, expect, it } from 'vitest';

/**
 * DESIGN.md "Register": user-visible Korean is 합니다체. This scans every non-test source file for
 * 해요체 endings and the 반말 plain endings an imperative or sentence must not use. Short labels
 * (noun or verb-stem captions) are not matched. Add an exact line to ALLOW only with a reason.
 */
const sources = import.meta.glob<string>(['/src/**/*.{ts,tsx}', '!/src/**/*.test.{ts,tsx}'], {
  query: '?raw',
  import: 'default',
  eager: true,
});

const HAEYO = /[가-힣](?:세요|해요|예요|에요|네요|죠|군요|나요|까요|어요|아요)(?![가-힣])/;
const BANMAL = /(?:한다|된다|했다|된다|있다|없다|않는다|았다|었다)(?=[.?!'"`<)]|$)/;
const ALLOW: string[] = [];

describe('Korean register', () => {
  it('has no 해요체 or 반말 sentence endings in the UI source', () => {
    const offenders: string[] = [];
    for (const [file, text] of Object.entries(sources)) {
      text.split('\n').forEach((line, index) => {
        if (/^\s*(\/\/|\*|\/\*)/.test(line) || ALLOW.some((allowed) => line.includes(allowed))) return;
        const hit = HAEYO.exec(line) ?? BANMAL.exec(line);
        if (hit) offenders.push(`${file}:${index + 1} ${hit[0]}`);
      });
    }
    expect(offenders).toEqual([]);
  });

  it('scans the source tree', () => {
    expect(Object.keys(sources).length).toBeGreaterThan(50);
  });
});
