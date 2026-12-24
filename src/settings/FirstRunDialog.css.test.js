import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

describe('FirstRunDialog stylesheet', () => {
  it('imports its own CSS, so a first launch shows it without the Settings chunk', () => {
    // App mounts this dialog eagerly while SettingsPage — and, when the import
    // lived only there, its stylesheet — is lazy. jsdom applies no CSS, so the
    // check is on the source.
    const src = readFileSync(resolve(process.cwd(), 'src/settings/FirstRunDialog.tsx'), 'utf8');
    expect(src).toMatch(/^import '\.\/settings\.css';$/m);
  });
});
