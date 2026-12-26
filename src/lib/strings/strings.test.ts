import { describe, expect, it } from 'vitest';
import { common } from './common';
import { limits } from './limits';
import { overview } from './overview';
import { pricing } from './pricing';
import { settings } from './settings';

const DICTS = { common, limits, overview, pricing, settings };

describe('strings', () => {
  // The same copy is read on macOS, Windows, and Linux, so naming one of them
  // describes someone else's computer to two thirds of the readers. This bit
  // hardest in the privacy lines, which are the strings it matters most to get
  // right: they told a Windows user their data stayed on a Mac.
  it('names no operating system, in any language', () => {
    for (const [name, dict] of Object.entries(DICTS)) {
      for (const [lang, entries] of Object.entries(dict)) {
        for (const [key, value] of Object.entries(entries as Record<string, string>)) {
          // A Limit is a rolling *window* (CONTEXT.md), so the plural is domain
          // vocabulary the Limits tab has to be able to say. Only these exact
          // phrases are excused, each one deliberately — and only with the noun
          // lowercase, because the operating system is a proper noun and always
          // capitalised. "completed Windows updates" still trips the guard, as
          // does any bare mention.
          const copy = value.replace(/\b(?:[Vv]endor|[Cc]ompleted|[Ll]imit) windows\b/g, '');
          expect(copy, `${name}.${lang}.${key}`).not.toMatch(
            /\bmac\b|\bmacs\b|macos|\bosx\b|windows|\blinux\b/i,
          );
        }
      }
    }
  });

  // The translator falls back to English for a missing key, so a half-added
  // string is invisible in English and silently bilingual for everyone else.
  // Every dictionary carries the same key universe in both languages.
  it('says everything in both languages', () => {
    for (const [name, dict] of Object.entries(DICTS)) {
      const en = Object.keys((dict as Record<string, object>).en).sort();
      const zh = Object.keys((dict as Record<string, object>)['zh-Hant']).sort();
      expect(zh, name).toEqual(en);
    }
  });

  // CONTEXT.md's entry for *Limit* carries an _Avoid_ list, and docs/agents/
  // domain.md makes it binding: a glossary term must not be swapped for a synonym
  // the glossary rejects. The Limits copy reached for "quota" anyway, in both
  // languages, in the very paragraph that discloses what the feature does — so
  // the rule is a test now rather than a comment. The domain word is "window".
  it('uses the Limits vocabulary, not the synonyms CONTEXT.md rejects', () => {
    const rejected = /\bquota\b|配額|\ballowance\b|\bthrottl|\brate limit/i;
    for (const [lang, entries] of Object.entries(limits)) {
      for (const [key, value] of Object.entries(entries as Record<string, string>)) {
        expect(value, `limits.${lang}.${key}`).not.toMatch(rejected);
      }
    }
  });

  // The panel checks live as the page does, and the question left it out from
  // 0.3.0 to 0.4.7. Both lines that say when checks run name it, by the name
  // Settings gives it.
  it('names the panel wherever it says when live checks run', () => {
    for (const lang of ['en', 'zh-Hant'] as const) {
      for (const key of ['limits.optinBounds', 'limits.optoutNote'] as const) {
        expect(limits[lang][key], `${lang}.${key}`).toContain(settings[lang]['settings.menuBar']);
      }
    }
  });

  // Same rule, second term: CONTEXT.md's *Unbooked Request* rejects "dropped",
  // "lost", "zero-token record" and "skipped". "Skipped" is the sharp one — the
  // Overview already says it about unrecognised log lines two elements away
  // (overview.scanSkipped, overview.scanNotice*), and reusing it here would
  // merge a line the parser could not read with a Request it read fine and
  // could not book. Different facts, different remedies, different words.
  it('uses the Unbooked Request vocabulary, not the synonyms CONTEXT.md rejects', () => {
    const rejected = /\bdropped\b|\blost\b|\bskipped\b|zero-token|遺失|遺漏|略過/i;
    for (const [lang, entries] of Object.entries(overview)) {
      for (const [key, value] of Object.entries(entries as Record<string, string>)) {
        if (!/unbooked/i.test(key)) continue;
        expect(value, `overview.${lang}.${key}`).not.toMatch(rejected);
      }
    }
  });

  // 限額 is the domain word for Limit itself (the tab is titled with it), and
  // 限額時段 — a Limit window — is its one legitimate estimate use. The compound
  // "token 限額" is different: it names the vendor token quota the estimate must
  // never claim or deny being — denying it contradicts the row (the English
  // "token limit" rationale), and asserting it is the barred quota sense. The
  // estimate denies being a vendor-reported *figure* (數字), nothing more.
  it('never says "token 限額" in an estimate string, and denies only the figure', () => {
    for (const [lang, entries] of Object.entries(limits)) {
      for (const [key, value] of Object.entries(entries as Record<string, string>)) {
        if (!key.startsWith('limits.est.')) continue;
        expect(value, `limits.${lang}.${key}`).not.toContain('token 限額');
      }
    }
    const zh = (limits['zh-Hant'] as Record<string, string>)['limits.est.explanation'];
    expect(zh).toMatch(/這不是供應商回報的 token 數字。$/);
  });
});
