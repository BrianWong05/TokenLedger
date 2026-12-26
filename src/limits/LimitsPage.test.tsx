/** @vitest-environment jsdom */

import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import LimitsPage from './LimitsPage';
import { LIVE_ENABLED_KEY, MODE_KEY, lastCheckKey, lastFailureKey, type LimitsPort } from './limits';
import type { SourceLimits } from '../types';
import { I18nProvider, type Lang } from '../lib/i18n';
import { makeFakeEstimate, makeReadyEstimate } from './limits.fake';
import { limits as limitStrings } from '../lib/strings/limits';
import { fill } from '../lib/format';

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const roots: Root[] = [];
afterEach(() => {
  for (const r of roots.splice(0)) act(() => r.unmount());
  document.body.replaceChildren();
  // A locale test must not leak its language into the next test's default.
  lang = 'en';
});

async function settle(times = 4) {
  for (let i = 0; i < times; i++) await act(async () => { await new Promise((r) => setTimeout(r, 0)); });
}

// 2026-08-12T00:00:00Z
const NOW_MS = 1_786_492_800_000;
const NOW = NOW_MS / 1000;
const HOUR = 3600;
const DAY = 24 * HOUR;
const LIVE_SOURCES = ['claude', 'codex', 'copilot', 'grok', 'antigravity'];

function fakePort(over: Partial<LimitsPort> & { store?: Record<string, string> } = {}): LimitsPort & {
  store: Record<string, string>;
  liveCalls: string[];
  limitsChanged: () => void;
} {
  const store = over.store ?? { [LIVE_ENABLED_KEY]: 'true' };
  const liveCalls: string[] = [];
  const changedListeners: Array<() => void> = [];
  return {
    store,
    liveCalls,
    // The backend's limits-changed event, hand-cranked.
    limitsChanged: () => { for (const cb of [...changedListeners]) cb(); },
    list: over.list ?? (() => Promise.resolve([])),
    checkLive:
      over.checkLive ??
      ((source: string): Promise<void> => {
        liveCalls.push(source);
        return Promise.resolve();
      }),
    scan: over.scan ?? (() => Promise.resolve(null)),
    onLimitsChanged:
      over.onLimitsChanged ??
      ((cb) => {
        changedListeners.push(cb);
        return () => {
          const at = changedListeners.indexOf(cb);
          if (at >= 0) changedListeners.splice(at, 1);
        };
      }),
    read: (k) => store[k] ?? null,
    write: (k, v) => { store[k] = v; },
  };
}

// A clock the test drives, so the fetch floor can be walked past deliberately
// rather than waited out.
let clock = NOW_MS;

// The language the next mount renders in. Module state rather than a parameter
// so `remount` cannot drop it: a tab switch does not change anyone's language,
// and a zh test that remounted into English would assert Chinese copy against an
// English render and fail for the wrong reason.
let lang: Lang = 'en';

// Wraps the page the way App.tsx does. Passing 'en' is not a no-op worth
// skipping: it is the same provider the shipped shell uses, so a locale test and
// an English test differ in one argument rather than in how they mount.
async function mount(port: LimitsPort, at = NOW_MS, inLang: Lang = 'en') {
  clock = at;
  lang = inLang;
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  roots.push(root);
  await act(async () =>
    root.render(
      <I18nProvider lang={lang}>
        <LimitsPage ports={{ limits: port }} now={() => clock} />
      </I18nProvider>,
    ),
  );
  await settle();
  return container;
}

/// Move both clocks together. Advancing only the fake timers leaves the injected
/// `now()` where it was, so the live floor never elapses and any fetch a timer
/// made would be swallowed by it — an assertion that no fetch happened would
/// then be unable to fail.
async function advance(ms: number) {
  clock += ms;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

// Same page, same stored preferences, same language, fresh mount — what a tab
// switch does.
async function remount(port: LimitsPort, at = clock) {
  for (const r of roots.splice(0)) act(() => r.unmount());
  return mount(port, at, lang);
}

const cardEls = (c: HTMLElement) => Array.from(c.querySelectorAll('.tl-lim-card')) as HTMLElement[];
const cardFor = (c: HTMLElement, label: string) =>
  cardEls(c).find((el) => el.querySelector('.tl-lim-name')?.textContent === label)!;
const rows = (card: HTMLElement) => Array.from(card.querySelectorAll('.tl-lim-row')) as HTMLElement[];
const btn = (c: HTMLElement, text: string) =>
  Array.from(c.querySelectorAll('button')).find((b) => b.textContent === text) as HTMLButtonElement;

const CODEX_WEEKLY: SourceLimits = {
  source: 'codex',
  plan: 'plus',
  usageResetsAvailable: 1,
  windows: [
    { windowKey: 'w10080', windowMinutes: 10080, usedPct: 59, resetsAt: NOW + 4 * DAY, observedAt: NOW - 3 * HOUR, via: 'live', estimate: makeFakeEstimate() },
  ],
};

const CLAUDE_LIVE: SourceLimits = {
  source: 'claude',
  plan: 'Team 5x',
  usageResetsAvailable: null,
  windows: [
    { windowKey: 'five_hour', windowMinutes: 300, usedPct: 18, resetsAt: NOW + 185 * 60, observedAt: NOW - 12, via: 'live', estimate: makeFakeEstimate() },
    { windowKey: 'seven_day', windowMinutes: 10080, usedPct: 59, resetsAt: NOW + 4 * DAY, observedAt: NOW - 12, via: 'live', estimate: makeFakeEstimate() },
    { windowKey: 'seven_day_zephyr', windowMinutes: 10080, usedPct: 37, resetsAt: NOW + 4 * DAY, observedAt: NOW - 12, via: 'live', estimate: makeFakeEstimate() },
  ],
};

// What the Claude desktop app's usage history yields (ADR-0027): a figure with
// no reset instant at all, on the `desktop` channel.
const CLAUDE_DESKTOP: SourceLimits = {
  source: 'claude',
  plan: 'default_claude_max_5x',
  usageResetsAvailable: null,
  windows: [
    { windowKey: 'five_hour', windowMinutes: 300, usedPct: 18, resetsAt: null, observedAt: NOW - 4 * 60, via: 'desktop', estimate: makeFakeEstimate() },
  ],
};

// Two pools over the same two durations — the shape no other Source has.
const ANTIGRAVITY_LIVE: SourceLimits = {
  source: 'antigravity',
  plan: 'Pro',
  usageResetsAvailable: null,
  windows: [
    { windowKey: '3p:w300', windowMinutes: 300, usedPct: 12, resetsAt: NOW + 2 * HOUR, observedAt: NOW - 120, via: 'live', estimate: makeFakeEstimate() },
    { windowKey: 'gemini:w300', windowMinutes: 300, usedPct: 58, resetsAt: NOW + 2 * HOUR, observedAt: NOW - 120, via: 'live', estimate: makeFakeEstimate() },
    { windowKey: '3p:w10080', windowMinutes: 10080, usedPct: 18, resetsAt: NOW + 4 * DAY, observedAt: NOW - 120, via: 'live', estimate: makeFakeEstimate() },
    { windowKey: 'gemini:w10080', windowMinutes: 10080, usedPct: 31, resetsAt: NOW + 4 * DAY, observedAt: NOW - 120, via: 'live', estimate: makeFakeEstimate() },
  ],
};

const GROK_CREDITS: SourceLimits = {
  source: 'grok',
  plan: 'SuperGrok',
  usageResetsAvailable: null,
  windows: [
    { windowKey: 'w10080', windowMinutes: 10080, usedPct: 16, resetsAt: NOW + 4 * DAY, observedAt: NOW - 3 * HOUR, via: 'live', estimate: makeFakeEstimate() },
  ],
};

describe('the opt-in disclosure', () => {
  it('stands under what is already known on first visit, and reads no credential', async () => {
    const port = fakePort({ store: {}, list: () => Promise.resolve([CLAUDE_DESKTOP]) });
    const c = await mount(port);

    expect(c.querySelector('.tl-lim-optin')).not.toBeNull();
    // One card, not five: nobody has looked for the other sign-ins, so "Sign-in
    // unavailable" would be a guess and "Check again" a dead button.
    expect(cardEls(c).map((el) => el.querySelector('.tl-lim-name')?.textContent)).toEqual(['Claude']);
    expect(c.querySelector('.tl-lim-trouble')).toBeNull();
    expect(
      cardEls(c)[0].compareDocumentPosition(c.querySelector('.tl-lim-optin')!) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(port.liveCalls).toEqual([]);
    // The bounds are part of the disclosure, not a footnote to add later.
    expect(c.querySelector('.tl-lim-optin .bounds')?.textContent).toMatch(/never on a timer/);
    // The bump orphans the old key, so an earlier yes is shown the new question
    // rather than being stretched over one nobody was asked.
    expect(c.querySelector('.tl-lim-optin .bounds')?.textContent).toMatch(
      /uses it once, and never keeps it/,
    );
  });

  it('asks again after the consent bump, and never reads the orphaned key', async () => {
    // A user who accepted `.3` — whose disclosure said only this page checks,
    // while the Menu Bar Extra panel did too — sees the disclosure again.
    const port = fakePort({
      store: { 'tl.limits.liveEnabled.3': 'true' },
      list: () => Promise.resolve([ANTIGRAVITY_LIVE]),
    });
    const c = await mount(port);

    expect(c.querySelector('.tl-lim-optin')).not.toBeNull();
    expect(port.liveCalls).toEqual([]);
  });

  it('enabling persists one boolean, checks live, and reveals the cards', async () => {
    const port = fakePort({ store: {}, list: () => Promise.resolve([CODEX_WEEKLY]) });
    const c = await mount(port);

    await act(async () => btn(c, 'Enable live limit checks').click());
    await settle();

    expect(port.store[LIVE_ENABLED_KEY]).toBe('true');
    expect(LIVE_ENABLED_KEY).toBe('tl.limits.liveEnabled.4');
    expect(port.liveCalls).toEqual(LIVE_SOURCES);
    expect(c.querySelector('.tl-lim-optin')).toBeNull();
    // Codex readings flowed from ordinary scans all along, so its card already
    // has history the moment the disclosure is dismissed.
    expect(rows(cardFor(c, 'Codex'))).toHaveLength(1);
  });
});

describe('turning live checks off', () => {
  // Found by its role: the pressed button goes, so a screen reader hears of the
  // switch only from here.
  const note = (c: HTMLElement) => c.querySelector('.tl-lim-toolbar [role="status"]')!.textContent;
  const turnOff = (c: HTMLElement) =>
    act(async () => btn(c, 'Turn off live limit checks').click());

  it('stops every check at once and on every later visit, while scans carry on', async () => {
    let scans = 0;
    const port = fakePort({
      list: () => Promise.resolve([CLAUDE_DESKTOP]),
      scan: () => { scans += 1; return Promise.resolve(null); },
    });
    const c = await mount(port);
    expect(port.liveCalls).toEqual(LIVE_SOURCES);

    // Past the floor, so nothing but the switch can be what holds a check back.
    clock += 61_000;
    await turnOff(c);
    expect(port.store[LIVE_ENABLED_KEY]).toBe('false');
    await act(async () => btn(c, 'Rescan').click());
    await settle();
    expect(scans).toBe(1);

    const again = await remount(port, clock + 61_000);
    expect(again.querySelector('.tl-lim-optin')).not.toBeNull();
    expect(rows(cardFor(again, 'Claude'))).toHaveLength(1);
    expect(port.liveCalls).toEqual(LIVE_SOURCES);
  });

  it('says which state it is in, and never "checked" or "checking" while off', async () => {
    const port = fakePort({
      list: () => Promise.resolve([CLAUDE_LIVE]),
      scan: () => new Promise(() => {}),
    });
    const c = await mount(port);
    expect(note(c)).toMatch(/live checks are on \(turn off below\)$/);
    expect(btn(c, 'Refresh')).toBeDefined();
    // First on its line, so a double-click on Enable cannot land on it.
    expect(btn(c, 'Turn off live limit checks').previousElementSibling).toBeNull();

    await turnOff(c);
    // On the pinned bar, because the disclosure can land below the fold.
    expect(note(c)).toMatch(/live checks are off \(turn on below\)$/);
    expect(btn(c, 'Turn off live limit checks')).toBeUndefined();
    expect(btn(c, 'Enable live limit checks')).toBeDefined();
    // Claude's statusline tap records on the live channel without a check.
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-fresh')?.textContent).toBe('updated just now');

    await act(async () => btn(c, 'Rescan').click());
    expect(btn(c, 'Scanning…')).toBeDefined();
  });

  it('reads the same in Traditional Chinese', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CLAUDE_LIVE]) }), NOW_MS, 'zh-Hant');
    expect(note(c)).toMatch(/即時查詢已啟用（可在下方停用）$/);
    await act(async () => btn(c, '停用即時限額查詢').click());
    expect(note(c)).toMatch(/即時查詢未啟用（可在下方啟用）$/);
    expect(btn(c, '啟用即時限額查詢')).toBeDefined();
    expect(btn(c, '重新掃描')).toBeDefined();
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-fresh')?.textContent).toBe('剛剛更新');
  });

  it('buys no check inside the floor by going off and on', async () => {
    const port = fakePort();
    const c = await mount(port);
    await turnOff(c);
    await act(async () => btn(c, 'Enable live limit checks').click());
    await settle();
    expect(port.store[LIVE_ENABLED_KEY]).toBe('true');
    expect(port.liveCalls).toEqual(LIVE_SOURCES);
  });

  it('keeps quiet about a check that was still running at the press', async () => {
    let fail = (_: Error) => {};
    const [session, ...later] = CLAUDE_LIVE.windows;
    const port = fakePort({
      list: () => Promise.resolve([{ ...CLAUDE_LIVE, windows: [{ ...session, resetsAt: NOW }, ...later] }]),
      checkLive: (source) =>
        source === 'claude' ? new Promise((_, reject) => { fail = reject; }) : Promise.resolve(),
    });
    const c = await mount(port);
    const drawn = () =>
      cardEls(c).map((el) => [el.querySelector('.tl-lim-name')?.textContent, rows(el).length]);
    await turnOff(c);
    expect(drawn()).toEqual([['Claude', 2]]);
    await act(async () => fail(new Error('not signed in: no sign-in found')));
    await settle();
    expect(drawn()).toEqual([['Claude', 2]]);
  });

  it('goes by the clock at the press, on a page that has stood open for hours', async () => {
    const port = fakePort({
      store: {
        [LIVE_ENABLED_KEY]: 'true',
        [lastFailureKey('claude')]: 'signed-out',
        [lastCheckKey('claude')]: String(NOW_MS),
      },
      list: () => Promise.resolve([CLAUDE_LIVE]),
      checkLive: () => new Promise(() => {}),
    });
    const c = await mount(port);
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-trouble')).not.toBeNull();

    // The Session has reset since, and the floor no longer holds the verdict.
    clock += 4 * HOUR * 1000;
    await turnOff(c);
    expect(rows(cardFor(c, 'Claude'))).toHaveLength(2);
    await act(async () => btn(c, 'Enable live limit checks').click());
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-trouble')).toBeNull();
  });

  it('never reads as off while the store still says on', async () => {
    let asked = 0;
    const port = fakePort({
      checkLive: () => {
        asked += 1;
        return Promise.reject(new Error('could not reach the vendor'));
      },
    });
    port.write = () => {}; // a store that refuses the write, floor stamps included
    const c = await mount(port);
    const before = asked;
    await turnOff(c);
    await settle();
    expect(note(c)).toMatch(/live checks are on \(turn off below\)$/);
    expect(btn(c, 'Turn off live limit checks')).toBeDefined();
    expect(asked, 'the press itself asks nobody').toBe(before);
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-trouble.error')).not.toBeNull();
  });
});

describe('the toolbar', () => {
  it('pins a window-drag strip at the window top so dragging never selects cards', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CODEX_WEEKLY]) }));
    expect(c.querySelector('.tl-lim-toolbar')?.hasAttribute('data-tauri-drag-region')).toBe(true);
  });
});

describe('card states', () => {
  it('renders a live card per window with its plan pill and freshness', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CLAUDE_LIVE, CODEX_WEEKLY]) }));

    const claude = cardFor(c, 'Claude');
    expect(claude.className).not.toMatch(/off/);
    expect(claude.querySelector('.tl-lim-plan')?.textContent).toBe('Team 5x');
    expect(claude.querySelector('.tl-lim-fresh')?.textContent).toBe('updated just now');
    expect(rows(claude)).toHaveLength(3);

    // Codex checks live now too; its stored readings' age is the fetch age.
    expect(cardFor(c, 'Codex').querySelector('.tl-lim-fresh')?.textContent).toBe(
      'updated 3h ago',
    );
    const resets = cardFor(c, 'Codex').querySelector('.tl-lim-usage-resets')!;
    expect(resets.textContent).toBe('↻1 Usage Reset');
    expect(resets.getAttribute('aria-label')).toBe('1 Usage Reset available');
    expect(claude.querySelector('.tl-lim-usage-resets')).toBeNull();
  });

  it('pluralises positive counts and shows zero neutrally', async () => {
    const source = (usageResetsAvailable: number): SourceLimits => ({
      ...CODEX_WEEKLY,
      usageResetsAvailable,
    });
    const plural = await mount(fakePort({ list: () => Promise.resolve([source(2)]) }));
    expect(cardFor(plural, 'Codex').querySelector('.tl-lim-usage-resets')?.textContent).toBe('↻2 Usage Resets');

    const zero = await remount(fakePort({ list: () => Promise.resolve([source(0)]) }));
    const badge = cardFor(zero, 'Codex').querySelector('.tl-lim-usage-resets')!;
    expect(badge.textContent).toBe('↻0 Usage Resets');
    expect(badge.className).toMatch(/zero/);
  });

  it('reads a live Source with no usable sign-in as unavailable', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CODEX_WEEKLY]) }));
    const claude = cardFor(c, 'Claude');

    expect(claude.className).toMatch(/off/);
    expect(claude.querySelector('.tl-lim-trouble .title')?.textContent).toBe(
      'Sign-in unavailable',
    );
    expect(claude.querySelector('.tl-lim-trouble .hint')?.textContent).toBe(
      'Run claude once to sign in or renew it, or check where claude stores its sign-in, then check again.',
    );
    expect(claude.querySelector('.tl-lim-plan')).toBeNull();
    expect(btn(claude, 'Check again')).toBeTruthy();
  });

  it('keeps a Companion failure distinct from being signed out', async () => {
    const port = fakePort({
      list: () => Promise.resolve([]),
      checkLive: () => Promise.reject(new Error('security find-generic-password exited 51')),
    });
    const c = await mount(port);
    const claude = cardFor(c, 'Claude');

    const trouble = claude.querySelector('.tl-lim-trouble')!;
    expect(trouble.className).toMatch(/error/);
    expect(trouble.querySelector('.title')?.textContent).toBe("Couldn't check");
    expect(trouble.querySelector('.hint')?.textContent).toBe(
      'security find-generic-password exited 51',
    );
    expect(btn(claude, 'Retry')).toBeTruthy();
  });

  it('keeps the held rows, dated, under a Companion failure line', async () => {
    // The 429 story: the vendor refused a fresh answer, but the Ledger still
    // holds readings from an earlier check. The verdict leads and the figures
    // stay visible under it, dated — a bare error card hid what was known.
    const staleClaude: SourceLimits = {
      ...CLAUDE_LIVE,
      windows: CLAUDE_LIVE.windows.map((w) => ({ ...w, observedAt: NOW - 3 * HOUR })),
    };
    const c = await mount(fakePort({
      list: () => Promise.resolve([staleClaude]),
      checkLive: (source) => source === 'claude'
        ? Promise.reject(new Error('the vendor rate-limited this check (429) — try again in a minute'))
        : Promise.resolve(),
    }));
    const claude = cardFor(c, 'Claude');

    expect(claude.className).toMatch(/off/);
    const trouble = claude.querySelector('.tl-lim-trouble')!;
    expect(trouble.className).toMatch(/error/);
    expect(trouble.querySelector('.hint')?.textContent).toContain('rate-limited');
    expect(btn(claude, 'Retry')).toBeTruthy();

    const heldRows = rows(claude);
    expect(heldRows).toHaveLength(3);
    // The verdict comes first; the rows follow it.
    expect(
      trouble.compareDocumentPosition(heldRows[0]) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    // The freshness line dates the held figures — the age IS the explanation.
    expect(claude.querySelector('.tl-lim-fresh')?.textContent).toBe('updated 3h ago');
  });

  it('renders a refused credential as sign-in unavailable, not as a failure', async () => {
    // The Companion marks this case with the "not signed in" prefix; the page
    // trusts that word, never the bare status code.
    const c = await mount(
      fakePort({
        list: () => Promise.resolve([]),
        checkLive: () =>
          Promise.reject(new Error('not signed in: Claude rejected the saved sign-in (401/403)')),
      }),
    );
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-trouble .title')?.textContent).toBe(
      'Sign-in unavailable',
    );
  });

  it('does not read a status code in an error message as being signed out', async () => {
    // A 403 the same token earns on one method while another succeeds is not a
    // sign-in problem — telling someone to re-authenticate a working login is
    // the exact confusion this page must avoid. The number in the text must not
    // flip the card.
    const c = await mount(
      fakePort({
        list: () => Promise.resolve([]),
        checkLive: () =>
          Promise.reject(
            new Error('the vendor answered 403 to retrieveUserQuotaSummary — PERMISSION_DENIED'),
          ),
      }),
    );
    const trouble = cardFor(c, 'Antigravity').querySelector('.tl-lim-trouble')!;
    expect(trouble.className).toMatch(/error/);
    expect(trouble.querySelector('.title')?.textContent).toBe("Couldn't check");
    expect(trouble.querySelector('.hint')?.textContent).toContain('PERMISSION_DENIED');
  });

  it('does not call a Codex home-specific credential failure a machine-wide sign-out', async () => {
    const c = await mount(fakePort({
      list: () => Promise.resolve([CODEX_WEEKLY]),
      checkLive: (source) => source === 'codex'
        ? Promise.reject(new Error('not signed in: no Codex sign-in found on this computer'))
        : Promise.resolve(),
    }));
    const codex = cardFor(c, 'Codex');
    expect(codex.className).toMatch(/off/);
    expect(codex.querySelector('.tl-lim-trouble .title')?.textContent).toBe(
      'Sign-in unavailable',
    );
    expect(codex.querySelector('.tl-lim-trouble .hint')?.textContent).toBe(
      'Run codex once to sign in or renew it, or check where codex stores its sign-in, then check again.',
    );
  });

  it('reads a live Source with nothing recorded as sign-in unavailable, naming its own CLI', async () => {
    // Every shipped Source is `live` now, so an absence means the credential.
    // The nothing-recorded (`logs`) state is exercised at the derive level.
    const c = await mount(fakePort({ list: () => Promise.resolve([]) }));
    const codex = cardFor(c, 'Codex');
    expect(codex.className).toMatch(/off/);
    expect(codex.querySelector('.tl-lim-trouble .title')?.textContent).toBe(
      'Sign-in unavailable',
    );
    expect(codex.querySelector('.tl-lim-trouble .hint')?.textContent).toBe(
      'Run codex once to sign in or renew it, or check where codex stores its sign-in, then check again.',
    );
    // Grok and Antigravity are live too — an empty card points at each one's own
    // CLI, not a blank.
    const grok = cardFor(c, 'Grok');
    expect(grok.querySelector('.tl-lim-trouble .hint')?.textContent).toBe(
      'Run grok once to sign in or renew it, or check where grok stores its sign-in, then check again.',
    );
    const antigravity = cardFor(c, 'Antigravity');
    expect(antigravity.querySelector('.tl-lim-trouble .hint')?.textContent).toBe(
      'Run antigravity once to sign in or renew it, or check where antigravity stores its sign-in, then check again.',
    );
  });

  it('keeps a Companion failure across tab switches inside the live-check floor', async () => {
    let checks = 0;
    const port = fakePort({
      list: () => Promise.resolve([CODEX_WEEKLY]),
      checkLive: (source) => {
        checks += 1;
        return source === 'claude'
          ? Promise.reject(new Error('could not reach the vendor: timed out'))
          : Promise.resolve();
      },
    });

    const first = await mount(port);
    expect(cardFor(first, 'Claude').querySelector('.tl-lim-trouble .title')?.textContent).toBe(
      "Couldn't check",
    );

    const second = await remount(port, NOW_MS + 30_000);
    const trouble = cardFor(second, 'Claude').querySelector('.tl-lim-trouble')!;
    expect(checks).toBe(LIVE_SOURCES.length);
    expect(trouble.querySelector('.title')?.textContent).toBe("Couldn't check");
    expect(trouble.querySelector('.hint')?.textContent).toBe('could not reach the vendor: timed out');
    // The failure is remembered per Source, so the three that answered thirty
    // seconds ago keep their own cards — one vendor being unreachable is not
    // evidence about any other.
    const codex = cardFor(second, 'Codex');
    expect(codex.querySelector('.tl-lim-trouble')).toBeNull();
    expect(rows(codex)).toHaveLength(1);
  });

  it('keeps a sign-in failure across tab switches inside the live-check floor', async () => {
    // The other half of #133. A credential failure has to survive the remount
    // exactly as a network one does: without it the card quietly falls back to
    // the Readings the Ledger already held and forgets the sign-in problem the
    // page had just reported.
    const port = fakePort({
      list: () => Promise.resolve([CODEX_WEEKLY]),
      checkLive: (source) => (source === 'codex'
        ? Promise.reject(new Error('not signed in: no Codex sign-in found on this computer'))
        : Promise.resolve()),
    });
    await mount(port);

    const second = await remount(port, NOW_MS + 30_000);
    const codex = cardFor(second, 'Codex');
    expect(codex.querySelector('.tl-lim-trouble .title')?.textContent).toBe('Sign-in unavailable');
    expect(rows(codex)).toHaveLength(0);
  });

  it('does not replay a failure from outside the live-check floor over held Readings', async () => {
    // A verdict older than the floor says nothing about now, and this mount is
    // already checking again. Replaying it would suppress the windows the
    // Ledger holds today to show yesterday's blip as a current fact.
    const c = await mount(fakePort({
      store: {
        [LIVE_ENABLED_KEY]: 'true',
        [lastFailureKey('codex')]: 'signed-out',
        [lastCheckKey('codex')]: String(NOW_MS - 24 * HOUR * 1000),
      },
      list: () => Promise.resolve([CODEX_WEEKLY]),
      checkLive: () => new Promise<void>(() => {}),
    }));

    const codex = cardFor(c, 'Codex');
    expect(codex.querySelector('.tl-lim-trouble')).toBeNull();
    expect(rows(codex)).toHaveLength(1);
  });

  it('does not let a straggling check leave a verdict the check after it disproved', async () => {
    // A check that is still running when the floor lifts can settle *after* its
    // successor started — the only way a stale verdict now reaches storage. The
    // successor succeeding is what has to clear it, or every remount inside the
    // floor replays a sign-in failure the app has since confirmed working.
    const codexChecks: { resolve: () => void; reject: (e: Error) => void }[] = [];
    const port = fakePort({
      list: () => Promise.resolve([CODEX_WEEKLY]),
      checkLive: (source) => (source === 'codex'
        ? new Promise<void>((resolve, reject) => { codexChecks.push({ resolve, reject }); })
        : Promise.resolve()),
    });
    await mount(port);

    // The user flips away mid-check and comes back past the floor, so a second
    // check starts while the first is still out.
    await remount(port, NOW_MS + 61_000);
    expect(codexChecks).toHaveLength(2);

    // The user signed in between the two, so the straggler fails and its
    // successor succeeds.
    await act(async () => codexChecks[0].reject(new Error('not signed in: no Codex sign-in found on this computer')));
    await settle();
    await act(async () => codexChecks[1].resolve());
    await settle();

    expect(port.store[lastFailureKey('codex')]).toBe('');
    const third = await remount(port, NOW_MS + 70_000);
    const codex = cardFor(third, 'Codex');
    expect(codex.querySelector('.tl-lim-trouble')).toBeNull();
    expect(rows(codex)).toHaveLength(1);
  });

  it('does not rehydrate a verdict older than the check currently in flight', async () => {
    // The settle handlers only reach the tree that started the check, and a tab
    // switch unmounts it. So a stamp saying "checking" must never sit beside a
    // verdict from before that check began, or the remount inside the floor
    // reports an outcome the running check has not reached yet.
    const port = fakePort({
      store: {
        [LIVE_ENABLED_KEY]: 'true',
        [lastFailureKey('codex')]: 'signed-out',
        [lastCheckKey('codex')]: String(NOW_MS - 24 * HOUR * 1000),
      },
      list: () => Promise.resolve([CODEX_WEEKLY]),
      checkLive: () => new Promise<void>(() => {}),
    });
    await mount(port);

    const second = await remount(port, NOW_MS + 2_000);
    const codex = cardFor(second, 'Codex');
    expect(codex.querySelector('.tl-lim-trouble')).toBeNull();
    expect(rows(codex)).toHaveLength(1);
  });

  it('does not claim a sign-in lookup completed while the check is in flight', async () => {
    const c = await mount(fakePort({
      list: () => Promise.resolve([]),
      checkLive: () => new Promise<void>(() => {}),
    }));

    // The header is the one place the two frames differ — the empty settled card
    // is byte-identical — so it carries the claim: while a check is outstanding
    // the page says so rather than presenting the situation as concluded.
    const busy = btn(c, 'Checking…');
    expect(busy).toBeTruthy();
    expect(busy.disabled).toBe(true);
    // And the body stays imperative throughout: it tells the reader what to do,
    // never that a lookup has been made and come back empty.
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-trouble .hint')?.textContent).toBe(
      'Run claude once to sign in or renew it, or check where claude stores its sign-in, then check again.',
    );
  });

  it('gives every catalogued limits Source a card and nobody else one', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([]) }));
    expect(cardEls(c).map((el) => el.querySelector('.tl-lim-name')?.textContent)).toEqual([
      'Claude',
      'Codex',
      'Copilot',
      'Grok',
      'Antigravity',
    ]);
  });
});

describe('bars', () => {
  it('draws the framed figure with a neutral time tick', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CLAUDE_LIVE]) }));
    const [session, weekly] = rows(cardFor(c, 'Claude'));

    // 82% left of the session window, with 185 of its 300 minutes to run.
    expect(session.querySelector('.tl-lim-num')?.textContent).toBe('82%');
    expect((session.querySelector('.tl-lim-bar .fill') as HTMLElement).style.width).toBe('82%');
    const tick = session.querySelector('.tl-lim-bar .tick') as HTMLElement;
    expect(tick.style.left).toBe(`${(185 / 300) * 100}%`);
    expect(tick.getAttribute('title')).toBe('now — 3h 5m until reset');

    expect(weekly.querySelector('.tl-lim-num')?.textContent).toBe('41%');
    expect(weekly.querySelector('.tl-lim-resets')?.textContent).toBe('Resets in 4d');
  });

  it('labels an unseen per-model window from its own key tail', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CLAUDE_LIVE]) }));
    const model = rows(cardFor(c, 'Claude'))[2];
    expect(model.querySelector('.tl-lim-label')?.textContent).toBe('ZephyrWeekly');
  });

  it('claims no period for a window whose key names none', async () => {
    const c = await mount(fakePort({
      list: () => Promise.resolve([{
        source: 'copilot',
        plan: 'individual_pro',
        usageResetsAvailable: null,
        windows: [{ windowKey: 'premium_requests', windowMinutes: null, usedPct: 25, resetsAt: NOW + 9 * DAY, observedAt: NOW, via: 'live', estimate: makeFakeEstimate() }],
      }]),
    }));
    expect(rows(cardFor(c, 'Copilot'))[0].querySelector('.tl-lim-label')?.textContent)
      .toBe('Premium requests');
  });

  it('names the pool on every Antigravity bar, since the duration alone addresses two', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([ANTIGRAVITY_LIVE]) }));
    const card = cardFor(c, 'Antigravity');

    expect(rows(card).map((r) => r.querySelector('.tl-lim-label')?.textContent)).toEqual([
      'Other models · Session',
      'Gemini · Session',
      'Other models · Weekly',
      'Gemini · Weekly',
    ]);
    // Same window, two pools, two different fill levels — which is the whole
    // reason the pool is in the key.
    expect(rows(card).map((r) => r.querySelector('.tl-lim-num')?.textContent)).toEqual([
      '88%', '42%', '82%', '69%',
    ]);
    expect(card.querySelector('.tl-lim-plan')?.textContent).toBe('Pro');
  });

  it('renders a pool nobody has named without dropping its bar', async () => {
    const c = await mount(fakePort({
      list: () => Promise.resolve([{
        source: 'antigravity',
        plan: null,
        usageResetsAvailable: null,
        windows: [{ windowKey: 'zephyr:w300', windowMinutes: 300, usedPct: 10, resetsAt: NOW + HOUR, observedAt: NOW, via: 'live', estimate: makeFakeEstimate() }],
      }]),
    }));
    expect(rows(cardFor(c, 'Antigravity'))[0].querySelector('.tl-lim-label')?.textContent)
      .toBe('zephyr · Session');
  });

  it('names Grok\'s one bar for the pool it meters, not for a rate-limit window', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([GROK_CREDITS]) }));
    const grok = cardFor(c, 'Grok');
    const [credits] = rows(grok);

    expect(rows(grok)).toHaveLength(1);
    expect(credits.querySelector('.tl-lim-label')?.textContent).toBe('Weekly credits');
    expect(credits.querySelector('.tl-lim-num')?.textContent).toBe('84%');
    expect(grok.querySelector('.tl-lim-plan')?.textContent).toBe('SuperGrok');
    // Grok is a `live` Source now, so the freshness line reads as a fetch age —
    // the reading may be the Companion's or the last logged one, but the card is
    // labelled live either way (the Codex model).
    expect(grok.querySelector('.tl-lim-fresh')?.textContent).toBe('updated 3h ago');
  });

  it('renders a used-up window as spent', async () => {
    const dry: SourceLimits = {
      source: 'codex',
      plan: 'plus',
      usageResetsAvailable: null,
      windows: [
        { windowKey: 'w300', windowMinutes: 300, usedPct: 100, resetsAt: NOW + HOUR, observedAt: NOW - 60, via: 'live', estimate: makeFakeEstimate() },
      ],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([dry]) }));
    const row = rows(cardFor(c, 'Codex'))[0];
    // The figure is ANNOTATED, not replaced. The page defaults to Left, so the
    // number here is the one the blank was introduced to suppress — a used-up
    // window has 0% left, and saying so is the point rather than the hazard.
    expect(row.querySelector('.tl-lim-num')?.textContent).toBe('0%');
    // Red, like the "used up" line beside it: 0% left is the driest tone there
    // is, and a neutral numeral would read as an ordinary figure.
    expect(row.querySelector('.tl-lim-num')?.className).toMatch(/dry/);
    const spent = row.querySelector('.tl-lim-resets')!;
    expect(spent.textContent).toBe('used up · resets in 1h');
    expect(spent.className).toMatch(/spent/);

    // The other framing of the same window, where the figure is 100% used. Both
    // are asserted because a blank passes neither, and one mode alone would let
    // a mode-conditional blank survive.
    await act(async () => btn(c, 'Used').click());
    await settle();
    expect(rows(cardFor(c, 'Codex'))[0].querySelector('.tl-lim-num')?.textContent).toBe('100%');
  });

  it('renders an expired epoch as full and unused', async () => {
    const stale: SourceLimits = {
      source: 'codex',
      plan: 'plus',
      usageResetsAvailable: null,
      windows: [
        { windowKey: 'w300', windowMinutes: 300, usedPct: 100, resetsAt: NOW - HOUR, observedAt: NOW - 2 * HOUR, via: 'live', estimate: makeFakeEstimate() },
      ],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([stale]) }));
    const row = rows(cardFor(c, 'Codex'))[0];
    expect(row.querySelector('.tl-lim-num')?.textContent).toBe('100%');
    expect(row.querySelector('.tl-lim-num')?.className).toMatch(/ok/);
  });
});

// ── figures read from the Claude desktop app (ADR-0027) ──

describe('a figure whose reset nobody named', () => {
  it('marks the unknown reset, and draws no tick to an instant it lacks', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CLAUDE_DESKTOP]) }));
    const row = rows(cardFor(c, 'Claude'))[0];

    // The figure the desktop app carried, drawn as it stands — not the 100%
    // an expired epoch synthesises, and not a countdown to nothing.
    //
    // The mark is compared against the dictionary so that changing the key's
    // value moves this test with it. That is drift protection and nothing
    // more: this row's mark reads the same in every locale, so no assertion
    // here can tell a read of the key from a hardcoded copy of its value.
    // The used-up case below is where that distinction is actually provable.
    expect(row.querySelector('.tl-lim-num')?.textContent).toBe('82%');
    expect(row.querySelector('.tl-lim-resets')?.textContent).toBe(
      limitStrings.en['limits.resetUnknown'],
    );
    expect(row.textContent).not.toMatch(/Resets in/);
    expect(row.querySelector('.tl-lim-bar .tick')).toBeNull();
  });

  it('keeps the figure of a used-up one that names no reset either', async () => {
    const dry: SourceLimits = {
      ...CLAUDE_DESKTOP,
      windows: [{ ...CLAUDE_DESKTOP.windows[0], usedPct: 100 }],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([dry]) }));
    const row = rows(cardFor(c, 'Claude'))[0];

    const spent = row.querySelector('.tl-lim-resets')!;
    expect(spent.textContent).toBe(
      fill(limitStrings.en['limits.spentUnknown'], {
        mark: limitStrings.en['limits.resetUnknown'],
      }),
    );
    expect(spent.className).toMatch(/spent/);
    // An absent reset withholds the COUNTDOWN, never the figure: how much is
    // gone is known here even though when it comes back is not.
    expect(row.querySelector('.tl-lim-num')?.textContent).toBe('0%');
  });

  // The twin above can only prove the VALUE matches; every locale spells the
  // bare mark the same way, so a hardcoded copy of it passes there. The
  // used-up line does not: zh-Hant spells it `已用盡 · {mark}`. Rendering it
  // in zh-Hant is therefore the one assertion in this file that fails when a
  // surface stops reading the dictionary and hardcodes English instead.
  it('spells the used-up line from the dictionary of the language in use', async () => {
    const dry: SourceLimits = {
      ...CLAUDE_DESKTOP,
      windows: [{ ...CLAUDE_DESKTOP.windows[0], usedPct: 100 }],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([dry]) }), NOW_MS, 'zh-Hant');
    const spent = rows(cardFor(c, 'Claude'))[0].querySelector('.tl-lim-resets')!;

    expect(spent.textContent).toBe(
      fill(limitStrings['zh-Hant']['limits.spentUnknown'], {
        mark: limitStrings['zh-Hant']['limits.resetUnknown'],
      }),
    );
    expect(spent.textContent).not.toBe(
      fill(limitStrings.en['limits.spentUnknown'], {
        mark: limitStrings.en['limits.resetUnknown'],
      }),
    );
  });

  it('dates the card by the channel the newest figure came through', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([CLAUDE_DESKTOP]) }));
    expect(cardFor(c, 'Claude').querySelector('.tl-lim-fresh')?.textContent).toBe(
      'from the Claude desktop app · 4m ago',
    );
  });

  it('names the newest channel on a card that mixes them, not the first it holds', async () => {
    const mixed: SourceLimits = {
      ...CLAUDE_LIVE,
      windows: [
        { ...CLAUDE_LIVE.windows[0], observedAt: NOW - 3 * HOUR },
        { ...CLAUDE_LIVE.windows[1], resetsAt: null, observedAt: NOW - 60, via: 'desktop' },
      ],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([mixed]) }));
    const claude = cardFor(c, 'Claude');

    // The live check is three hours old and the desktop figure is a minute
    // old, so the one line reports the desktop one. Both bars still draw.
    expect(claude.querySelector('.tl-lim-fresh')?.textContent).toBe(
      'from the Claude desktop app · 1m ago',
    );
    expect(rows(claude)).toHaveLength(2);
  });

  it('keeps the bars and known plan, with a dead sign-in noted beneath them', async () => {
    const liveCalls: string[] = [];
    const port = fakePort({
      list: () => Promise.resolve([CLAUDE_DESKTOP]),
      checkLive: (source) => {
        liveCalls.push(source);
        return source === 'claude'
          ? Promise.reject(new Error('not signed in: Claude rejected the saved sign-in (401/403)'))
          : Promise.resolve();
      },
    });
    const c = await mount(port);
    const claude = cardFor(c, 'Claude');

    // Desktop figures and the last reported plan survive a failed live check.
    expect(rows(claude)).toHaveLength(1);
    expect(claude.querySelector('.tl-lim-plan')?.textContent).toBe('Max 5x');
    // And the full trouble face is gone: its title is nowhere on the card.
    expect(claude.textContent).not.toContain('Sign-in unavailable');
    expect(claude.textContent).toContain(
      'Live check unavailable · run claude once to sign in, or keep using the Claude desktop app',
    );

    // The note sits UNDER the bars — above them it would read as the verdict
    // on the card rather than as a footnote to figures that are still true.
    const note = Array.from(claude.querySelectorAll('span')).find((el) =>
      el.textContent?.startsWith('Live check unavailable'),
    )!;
    expect(
      rows(claude)[0].compareDocumentPosition(note) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // The way back is a working button, not a label: past the fetch floor it
    // checks again.
    const before = liveCalls.length;
    clock = NOW_MS + 61_000;
    await act(async () => btn(claude, 'Check again').click());
    await settle();
    expect(liveCalls.length).toBeGreaterThan(before);
  });

  it('still blanks a signed-out card whose figures all came from the live check', async () => {
    // The rule above turns on the desktop channel alone. A stored live figure
    // may belong to the login that just died, so this card keeps today's bare
    // face — the full trouble, no bars, no note.
    const c = await mount(fakePort({
      list: () => Promise.resolve([CLAUDE_LIVE]),
      checkLive: (source) => (source === 'claude'
        ? Promise.reject(new Error('not signed in: Claude rejected the saved sign-in (401/403)'))
        : Promise.resolve()),
    }));
    const claude = cardFor(c, 'Claude');

    expect(rows(claude)).toHaveLength(0);
    expect(claude.querySelector('.tl-lim-trouble .title')?.textContent).toBe('Sign-in unavailable');
    expect(claude.textContent).not.toContain('Live check unavailable');
  });
});

describe('the Left/Used toggle', () => {
  it('flips every figure, keeps the colors, and remembers the choice', async () => {
    let reads = 0;
    const port = fakePort({
      list: () => {
        reads += 1;
        return Promise.resolve([CODEX_WEEKLY]);
      },
    });
    const c = await mount(port);
    const row = () => rows(cardFor(c, 'Codex'))[0];

    expect(row().querySelector('.tl-lim-num')?.textContent).toBe('41%');
    const toneBefore = row().querySelector('.tl-lim-bar')?.className;
    const readsBefore = reads;

    await act(async () => btn(c, 'Used').click());
    await settle();

    // The toggle reframes what is already held: it neither re-reads the stored
    // Readings nor asks a vendor, so the estimate beside the bar is the same
    // one converted differently, never a fresh one.
    expect(reads, 'the toggle re-reads nothing').toBe(readsBefore);
    expect(port.liveCalls, 'the toggle fetches nothing').toEqual(LIVE_SOURCES);

    expect(row().querySelector('.tl-lim-num')?.textContent).toBe('59%');
    expect(row().querySelector('.tl-lim-bar')?.className).toBe(toneBefore);
    // The tick flips with the framing: 4/7 left becomes 3/7 elapsed.
    expect((row().querySelector('.tl-lim-bar .tick') as HTMLElement).style.left).toBe(
      `${100 - (4 / 7) * 100}%`,
    );
    expect(port.store[MODE_KEY]).toBe('used');
  });

  it('starts from the remembered choice', async () => {
    const port = fakePort({
      store: { [LIVE_ENABLED_KEY]: 'true', [MODE_KEY]: 'used' },
      list: () => Promise.resolve([CODEX_WEEKLY]),
    });
    const c = await mount(port);
    expect(rows(cardFor(c, 'Codex'))[0].querySelector('.tl-lim-num')?.textContent).toBe('59%');
  });
});

describe('fetch policy', () => {
  it('re-reads at nextEvaluationAt, and asks no vendor to do it', async () => {
    // The spec's fourth evaluation trigger: "at nextEvaluationAt while the page
    // is open… the frontend runs one local timer and reissues the ordinary
    // Limits query; it does not fetch a vendor or trigger background polling."
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      let reads = 0;
      const due = NOW + 600;
      const port = fakePort({
        list: () => {
          reads += 1;
          return Promise.resolve([
            {
              ...CODEX_WEEKLY,
              windows: [
                {
                  ...CODEX_WEEKLY.windows[0],
                  estimate: makeFakeEstimate({ nextEvaluationAt: due }),
                },
              ],
            },
          ]);
        },
      });
      await mount(port);
      const readsAfterOpen = reads;
      const callsAfterOpen = port.liveCalls.length;

      // Nothing before the moment the evaluation named.
      await advance(599_000);
      expect(reads, 'nothing re-read before the named second').toBe(readsAfterOpen);

      // And exactly one re-read at it — of the stored Readings, not the vendor.
      // The injected clock advances with the timers, so by now the live floor is
      // long past: a fetch here would be permitted, which is what makes the
      // assertion below able to fail at all.
      await advance(2_000);
      await settle();
      expect(reads, 'the timer reissues the ordinary query').toBe(readsAfterOpen + 1);
      expect(port.liveCalls.length, 'the timer calls no vendor').toBe(callsAfterOpen);
    } finally {
      vi.useRealTimers();
    }
  });

  it('sets no timer for a window whose answer no clock can change', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      let reads = 0;
      const port = fakePort({
        list: () => {
          reads += 1;
          // makeFakeEstimate's default: nextEvaluationAt null.
          return Promise.resolve([CODEX_WEEKLY]);
        },
      });
      await mount(port);
      const after = reads;

      await advance(6 * 60 * 60_000);
      expect(reads, 'a null nextEvaluationAt schedules nothing').toBe(after);
    } finally {
      vi.useRealTimers();
    }
  });

  it('waits for the soonest of the windows, not the last', async () => {
    // Every window names its own moment; the page has one timer, so it belongs
    // to the earliest. Taking the latest would leave the nearest answer stale
    // for as long as the furthest one is away.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      let reads = 0;
      const port = fakePort({
        list: () => {
          reads += 1;
          return Promise.resolve([
            {
              ...CLAUDE_LIVE,
              windows: [
                {
                  ...CLAUDE_LIVE.windows[0],
                  estimate: makeFakeEstimate({ nextEvaluationAt: NOW + 4 * HOUR }),
                },
                {
                  ...CLAUDE_LIVE.windows[1],
                  estimate: makeFakeEstimate({ nextEvaluationAt: NOW + 600 }),
                },
              ],
            },
          ]);
        },
      });
      await mount(port);
      const after = reads;

      await advance(601_000);
      await settle();
      expect(reads, 'the soonest window is what the timer waited for').toBe(after + 1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('schedules nothing for a moment already past', async () => {
    // An evaluation read from the wire can name a second that has already gone
    // by — the page held the answer while the clock moved. A negative delay is
    // an immediate timeout, and a timeout that reloads and reschedules itself is
    // the background polling the spec forbids, so the past is filtered out.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      let reads = 0;
      const port = fakePort({
        list: () => {
          reads += 1;
          return Promise.resolve([
            {
              ...CODEX_WEEKLY,
              windows: [
                {
                  ...CODEX_WEEKLY.windows[0],
                  estimate: makeFakeEstimate({ nextEvaluationAt: NOW - 3_600 }),
                },
              ],
            },
          ]);
        },
      });
      await mount(port);
      const after = reads;

      await advance(60_000);
      expect(reads, 'a past nextEvaluationAt schedules nothing').toBe(after);
    } finally {
      vi.useRealTimers();
    }
  });

  it('never checks live on a timer', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const port = fakePort({ list: () => Promise.resolve([CLAUDE_LIVE]) });
      await mount(port);
      expect(port.liveCalls).toEqual(LIVE_SOURCES);

      // Nothing polls: time alone adds no calls, however much of it passes.
      await act(async () => { await vi.advanceTimersByTimeAsync(30 * 60_000); });
      expect(port.liveCalls).toEqual(LIVE_SOURCES);
    } finally {
      vi.useRealTimers();
    }
  });

  it('holds the floor against Refresh, which no button may override', async () => {
    // The floor is a promise to the vendor's endpoint, so "a person asked" is
    // what permits a call at all, never what exempts it from the floor.
    const port = fakePort({ list: () => Promise.resolve([CLAUDE_LIVE]) });
    const c = await mount(port);
    expect(port.liveCalls).toEqual(LIVE_SOURCES);

    await act(async () => btn(c, 'Refresh').click());
    await settle();
    expect(port.liveCalls, 'inside the floor, Refresh does not fetch').toEqual(LIVE_SOURCES);

    // Past the floor, the same press does.
    clock = NOW_MS + 61_000;
    await act(async () => btn(c, 'Refresh').click());
    await settle();
    expect(port.liveCalls).toEqual([...LIVE_SOURCES, ...LIVE_SOURCES]);
  });

  it('keeps the floor across tab switches, which unmount the page', async () => {
    // The shell mounts this page on demand, so "page open" is a fresh mount.
    // A floor held in component state would reset with it, and flipping away
    // and back would fetch again immediately.
    const port = fakePort({ list: () => Promise.resolve([CLAUDE_LIVE]) });
    await mount(port);
    expect(port.liveCalls).toEqual(LIVE_SOURCES);

    await remount(port, NOW_MS + 30_000);
    expect(port.liveCalls, 'still inside the floor').toEqual(LIVE_SOURCES);

    await remount(port, NOW_MS + 61_000);
    expect(port.liveCalls, 'past it, a page open checks again').toEqual([
      ...LIVE_SOURCES, ...LIVE_SOURCES,
    ]);
  });

  it('runs an ordinary scan on Refresh, which is how a logs Source updates', async () => {
    let scans = 0;
    let finish!: () => void;
    const port = fakePort({
      list: () => Promise.resolve([CODEX_WEEKLY]),
      scan: () => {
        scans += 1;
        return new Promise((r) => { finish = () => r(null); });
      },
    });
    const c = await mount(port);
    expect(scans).toBe(0);

    await act(async () => btn(c, 'Refresh').click());
    // The scan shows as one: inside the live floor this is the button's only
    // feedback, and without it an unchanged logs card made Refresh look broken.
    const busy = btn(c, 'Checking…');
    expect(busy).toBeTruthy();
    expect(busy.disabled).toBe(true);

    await act(async () => finish());
    await settle();
    expect(scans).toBe(1);
    expect(btn(c, 'Refresh')).toBeTruthy();
  });
});

// ── the evidence line (spec "UI → Ready" and "UI → Withheld states") ──

// 59% used, so 41% left. 350K per point makes the figures land on round
// numbers a reader could check by hand: 41 × 350K = 14.35M -> "14M".
const READY: SourceLimits = {
  ...CODEX_WEEKLY,
  windows: [{ ...CODEX_WEEKLY.windows[0], estimate: makeReadyEstimate(350_000, 4, 3) }],
};

const withheld = (state: 'gathering' | 'unstable' | 'stale' | 'blocked'): SourceLimits => {
  const base = makeFakeEstimate();
  return {
    ...CODEX_WEEKLY,
    windows: [{
      ...CODEX_WEEKLY.windows[0],
      // Hostile on purpose: a figure the backend's union cannot even spell
      // beside a withheld state, forced past the compiler so the row proves it
      // reads the state rather than reaching for a number that happens to be
      // in the payload.
      estimate: {
        ...base,
        state,
        tokensPerPct: 350_000,
        explanation: { ...base.explanation, qualifyingEpochs: 2 },
      } as unknown as SourceLimits['windows'][number]['estimate'],
    }],
  };
};

const estOf = (c: HTMLElement) => rows(cardFor(c, 'Codex'))[0].querySelector('.tl-lim-est')!;

// What a reader actually sees: the screen-reader-only words come out, so an
// assertion about the visible line can never be satisfied by text only a screen
// reader hears (and the reverse assertions below catch the mirror mistake).
const seen = (el: Element | null | undefined) => {
  if (!el) return null;
  const copy = el.cloneNode(true) as HTMLElement;
  for (const hidden of copy.querySelectorAll('.tl-sr-only')) hidden.remove();
  return copy.textContent;
};

describe('the scan trigger', () => {
  it('reissues the stored query when a scan lands relevant Reading changes', async () => {
    // The backend emits limits-changed only when a scan wrote or revised
    // Readings (spec: "Evaluation timing"); the page's whole part is to
    // re-read. No vendor is called: the fake's checkLive counter must not move.
    let lists = 0;
    const port = fakePort({
      list: () => {
        lists += 1;
        return Promise.resolve([CODEX_WEEKLY]);
      },
    });
    await mount(port);
    const before = lists;
    const checks = port.liveCalls.length; // page-open live checks, not the event's

    await act(async () => port.limitsChanged());
    expect(lists).toBe(before + 1);
    expect(port.liveCalls.length).toBe(checks);
  });
});

describe('the Ready evidence line', () => {
  it('sits under the bar with both approximate figures and the core epoch count', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([READY]) }));
    const row = rows(cardFor(c, 'Codex'))[0];
    const est = estOf(c);

    // Beneath the bar, inside the body — so the big numeral keeps its column.
    expect(est.previousElementSibling?.className).toContain('tl-lim-bar');
    expect(est.parentElement?.className).toBe('tl-lim-body');
    expect(row.querySelector('.tl-lim-num')?.textContent).toBe('41%');

    expect(seen(est.querySelector('.main'))).toBe('≈14M tokens left');
    expect(seen(est.querySelector('.rate'))).toBe('≈350K / 1%');
    // Four of the seven candidates are in the stable core; the line reports the
    // four, never the seven.
    expect(est.querySelector('.origin')?.textContent).toBe('from 4 consistent completed windows');
  });

  it('says "approximately" to a screen reader rather than leaning on the symbol', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([READY]) }));
    const main = estOf(c).querySelector('.main')!;

    expect(main.querySelector('[aria-hidden="true"]')?.textContent).toBe('≈');
    expect(main.querySelector('.tl-sr-only')?.textContent).toBe('approximately ');
    // The two never both reach one audience: the symbol is hidden from the
    // accessibility tree, the word is hidden from the eye.
    expect(main.querySelector('.tl-sr-only')?.getAttribute('aria-hidden')).toBeNull();
  });

  it('changes only the selected figure when the framing flips', async () => {
    const port = fakePort({ list: () => Promise.resolve([READY]) });
    const c = await mount(port);
    const rate = () => seen(estOf(c).querySelector('.rate'));
    const origin = () => seen(estOf(c).querySelector('.origin'));
    const [rateBefore, originBefore] = [rate(), origin()];

    expect(seen(estOf(c).querySelector('.main'))).toBe('≈14M tokens left');

    await act(async () => btn(c, 'Used').click());
    await settle();

    expect(seen(estOf(c).querySelector('.main'))).toBe('≈21M tokens used');
    expect(rate()).toBe(rateBefore);
    expect(origin()).toBe(originBefore);
  });

  it('hides the selected figure on a used-up window, keeping the rest', async () => {
    const spent: SourceLimits = {
      ...READY,
      windows: [{ ...READY.windows[0], usedPct: 100 }],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([spent]) }));
    const est = estOf(c);

    // Neither "≈0 tokens left" nor a prominent whole-window figure.
    expect(est.querySelector('.main')).toBeNull();
    expect(est.textContent).not.toMatch(/tokens (left|used)/);
    expect(seen(est.querySelector('.rate'))).toBe('≈350K / 1%');
    expect(est.querySelector('.origin')?.textContent).toBe('from 4 consistent completed windows');
    expect(est.querySelector('.tl-lim-est-info')).not.toBeNull();
  });

  it('says "window" singular when one epoch carries the core', async () => {
    const one: SourceLimits = {
      ...READY,
      windows: [{ ...READY.windows[0], estimate: makeReadyEstimate(350_000, 1) }],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([one]) }));
    expect(estOf(c).querySelector('.origin')?.textContent).toBe(
      'from 1 consistent completed window',
    );
  });

  it('draws no line at all when a ready evaluation brings no usable ratio', async () => {
    const broken: SourceLimits = {
      ...READY,
      windows: [{
        ...READY.windows[0],
        // A ready payload whose number went missing — impossible in the union,
        // forced past the compiler so the runtime guard is what gets tested.
        estimate: {
          ...makeReadyEstimate(350_000),
          tokensPerPct: undefined,
        } as unknown as SourceLimits['windows'][number]['estimate'],
      }],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([broken]) }));

    // A broken contract is not a withheld estimate and must not wear its face —
    // and above all must not reach a person as "≈NaN".
    expect(rows(cardFor(c, 'Codex'))[0].querySelector('.tl-lim-est')).toBeNull();
    expect(cardFor(c, 'Codex').textContent).not.toMatch(/NaN/);
  });
});

describe('the Ready info control', () => {
  const infoOf = (c: HTMLElement) =>
    estOf(c).querySelector('.tl-lim-est-info') as HTMLButtonElement;

  it('is a real focusable button, not a hover target', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([READY]) }));
    const info = infoOf(c);

    expect(info.tagName).toBe('BUTTON');
    expect(info.type).toBe('button');
    expect(info.getAttribute('aria-label')).toBe('About this estimate');
    info.focus();
    expect(document.activeElement).toBe(info);
    // Keyboard operability comes from being a native button, which the platform
    // activates on Enter and Space — jsdom synthesises no click from a keydown,
    // so dispatching one would prove nothing. What IS checkable is that nothing
    // takes the control out of the tab order or disables it.
    expect(info.tabIndex, 'the control stays in the tab order').toBeGreaterThanOrEqual(0);
    expect(info.disabled).toBe(false);
    expect(info.getAttribute('aria-disabled')).toBeNull();
  });

  it('exposes the same explanation to assistive technology whether open or shut', async () => {
    const c = await mount(fakePort({ list: () => Promise.resolve([READY]) }));
    const info = infoOf(c);
    const described = () => document.getElementById(info.getAttribute('aria-describedby')!)!;

    // 350K per point → 35M at 100%, labelled as a LOCAL equivalent and
    // explicitly not something the vendor reported.
    const expected =
      'Approximation from matching token use across consistent completed Limit windows. ' +
      'Local equivalent at 100%: approximately 35M tokens. ' +
      'It is not a vendor-reported token figure.';
    expect(described().textContent).toBe(expected);

    expect(info.getAttribute('aria-expanded')).toBe('false');
    await act(async () => info.click());
    // Opening reveals the same node to the eye; it never swaps in other words.
    expect(info.getAttribute('aria-expanded')).toBe('true');
    expect(described().className).toBe('note');
    expect(described().textContent).toBe(expected);

    await act(async () => info.click());
    expect(info.getAttribute('aria-expanded')).toBe('false');
    expect(described().className).toBe('tl-sr-only');
  });
});

describe('a withheld estimate', () => {
  const COPY = {
    gathering: ['Not enough data', '2 of 3 recent completed windows collected'],
    unstable: ['Estimate withdrawn', 'Recent local history does not form one consistent evidence set'],
    stale: ['Estimate out of date', 'Fewer than 3 qualifying completed windows remain recent'],
    blocked: ['Estimate unavailable', 'Matching local Usage Records or Source completeness cannot be verified'],
  } as const;

  for (const [state, [title, detail]] of Object.entries(COPY)) {
    it(`renders the approved neutral copy for ${state}, and no figure anywhere`, async () => {
      const port = fakePort({ list: () => Promise.resolve([withheld(state as 'blocked')]) });
      const c = await mount(port);
      const est = estOf(c);

      expect(est.getAttribute('data-state')).toBe(state);
      expect(est.querySelector('.title')?.textContent).toBe(title);
      expect(est.querySelector('.detail')?.textContent).toBe(detail);

      // No estimate reaches the eye, the accessibility tree, or a tooltip: the
      // whole line is the copy above, there is no info control to open, and
      // nothing carries a title.
      expect(est.querySelector('.tl-lim-est-info')).toBeNull();
      expect(est.querySelector('[title]')).toBeNull();
      expect(est.querySelector('[aria-label]')).toBeNull();
      expect(est.textContent).toBe(title + detail);
      expect(est.textContent).not.toMatch(/350|35M|≈|token/i);
    });
  }

  it('borrows none of the scarcity tones, whatever the Limit is doing', async () => {
    const dry: SourceLimits = {
      ...withheld('blocked'),
      windows: [{ ...withheld('blocked').windows[0], usedPct: 95 }],
    };
    const c = await mount(fakePort({ list: () => Promise.resolve([dry]) }));

    // The bar is in danger; the estimate line still says nothing about urgency.
    expect(rows(cardFor(c, 'Codex'))[0].querySelector('.tl-lim-bar')?.className).toContain('dry');
    expect(estOf(c).className).toBe('tl-lim-est');
  });
});

// ── the same line in Traditional Chinese (spec "UI → Localization") ──

describe('the evidence line in Traditional Chinese', () => {
  const zh = (stored: SourceLimits[]) =>
    mount(fakePort({ list: () => Promise.resolve(stored) }), NOW_MS, 'zh-Hant');

  it('renders Ready from the approved copy, in the reader’s own grouping', async () => {
    const c = await zh([READY]);
    const est = estOf(c);

    // Chinese counts in 萬, so the figure English renders "14M" reads "1400萬" —
    // the same number, grouped the way the reader groups it. A dictionary alone
    // could not do this; the locale has to reach the formatter.
    expect(seen(est.querySelector('.main'))).toBe('剩餘 ≈1400萬 個 token');
    expect(seen(est.querySelector('.rate'))).toBe('≈35萬 / 1%');
    expect(est.querySelector('.origin')?.textContent).toBe('根據 4 個一致的已完成時段');
  });

  it('speaks 約 where English speaks "approximately"', async () => {
    const c = await zh([READY]);
    const main = estOf(c).querySelector('.main')!;

    // The symbol stays the symbol in both languages; only the spoken word
    // translates, and it sits where Chinese grammar puts it — ahead of the
    // figure, inside the phrase, which is why the template places {tokens}
    // rather than the component prefixing a marker.
    expect(main.querySelector('[aria-hidden="true"]')?.textContent).toBe('≈');
    expect(main.querySelector('.tl-sr-only')?.textContent).toBe('約 ');
  });

  it('flips to the used phrasing rather than translating a word into it', async () => {
    const port = fakePort({ list: () => Promise.resolve([READY]) });
    const c = await mount(port, NOW_MS, 'zh-Hant');

    await act(async () => btn(c, '已用').click());
    await settle();

    expect(seen(estOf(c).querySelector('.main'))).toBe('已用 ≈2100萬 個 token');
    expect(seen(estOf(c).querySelector('.rate'))).toBe('≈35萬 / 1%');
  });

  it('carries the whole explanation, including the 100% local equivalent', async () => {
    const c = await zh([READY]);
    const info = estOf(c).querySelector('.tl-lim-est-info')!;
    const note = document.getElementById(info.getAttribute('aria-describedby')!)!;

    expect(info.getAttribute('aria-label')).toBe('關於這個估算');
    expect(note.textContent).toBe(
      '根據多個一致且已完成限額時段的相符 token 用量作近似估算。'
      + '本機 100% 等值：約 3500萬 個 token。這不是供應商回報的 token 數字。',
    );
  });

  const WITHHELD_ZH = {
    gathering: ['資料不足', '最近需要 3 個時段，目前有 2 個'],
    unstable: ['估算已撤回', '最近的本機歷史並不一致'],
    stale: ['估算已過期', '最近仍合資格的已完成時段少於 3 個'],
    blocked: ['無法估算', '無法驗證相符的本機用量或來源完整性'],
  } as const;

  for (const [state, [title, detail]] of Object.entries(WITHHELD_ZH)) {
    it(`renders ${state} from the approved copy, still with no figure`, async () => {
      const c = await zh([withheld(state as 'blocked')]);
      const est = estOf(c);

      expect(est.getAttribute('data-state')).toBe(state);
      expect(est.querySelector('.title')?.textContent).toBe(title);
      expect(est.querySelector('.detail')?.textContent).toBe(detail);
      // The withheld rule is not an English rule: the hostile fixture's
      // `tokensPerPct` must not surface in this language either.
      expect(est.textContent).toBe(title + detail);
      expect(est.textContent).not.toMatch(/35萬|3500萬|350|≈|token/i);
    });
  }

  it('compacts a figure large enough to change unit in one language only', async () => {
    // 4.82M per point at 41% left is 197M — "200M" in English, "2億" in Chinese.
    // English rolls at a thousand, Chinese at 萬 and again at 億, so a fixture
    // that only ever crossed K/M could pass with the locale ignored.
    const big: SourceLimits = {
      ...READY,
      windows: [{ ...READY.windows[0], estimate: makeReadyEstimate(4_820_000, 3) }],
    };

    const c = await zh([big]);
    expect(seen(estOf(c).querySelector('.main'))).toBe('剩餘 ≈2億 個 token');
    expect(seen(estOf(c).querySelector('.rate'))).toBe('≈480萬 / 1%');

    const en = await mount(fakePort({ list: () => Promise.resolve([big]) }), NOW_MS, 'en');
    expect(seen(estOf(en).querySelector('.main'))).toBe('≈200M tokens left');
    expect(seen(estOf(en).querySelector('.rate'))).toBe('≈4.8M / 1%');
  });
});

describe('the epoch count’s grammar', () => {
  const withCore = (core: number) => ({
    ...READY,
    windows: [{ ...READY.windows[0], estimate: makeReadyEstimate(350_000, core) }],
  });
  const origin = (c: HTMLElement) => estOf(c).querySelector('.origin')?.textContent;

  it('splits at one for English, and at one only', async () => {
    for (const [core, expected] of [
      [1, 'from 1 consistent completed window'],
      [2, 'from 2 consistent completed windows'],
      [5, 'from 5 consistent completed windows'],
    ] as const) {
      const c = await mount(fakePort({ list: () => Promise.resolve([withCore(core)]) }), NOW_MS, 'en');
      expect(origin(c), `core=${core}`).toBe(expected);
    }
  });

  it('never inflects for Chinese, which has no plural to inflect', async () => {
    // Chinese reads the same at one as at five — the count reaches the sentence
    // through interpolation, never through a second wording.
    for (const core of [1, 2, 5]) {
      const c = await mount(
        fakePort({ list: () => Promise.resolve([withCore(core)]) }), NOW_MS, 'zh-Hant',
      );
      expect(origin(c), `core=${core}`).toBe(`根據 ${core} 個一致的已完成時段`);
    }
  });
});
