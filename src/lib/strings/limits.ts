// Limits-tab strings. en is the key universe, zh-Hant is natural Traditional
// Chinese for a Hong Kong developer; {tokens} are interpolated via fill().
//
// Two vocabulary rules bind this module. A *Limit* is a rolling window with a
// ceiling that a Source's vendor imposes on the subscription (CONTEXT.md), and
// the synonyms that glossary tells us to avoid are avoided here too — no "rate
// limit", "quota", "allowance", "cap", or "throttle", in copy or in a comment.
// The copy says "window", which is the domain word. And no string
// here may name an operating system or one of its features: the same copy is
// read on every platform, and the credential this page discloses lives in a
// system keystore on one and a file on the others. The neutral phrasing below is
// what the spec's copy becomes once that rule is applied (strings.test.ts pins
// the first half of it).
export const limits = {
  en: {
    'limits.title': 'Limits',
    'limits.note': 'Vendor windows, not your spend · live checks are on (turn off below)',
    'limits.noteOff': 'Vendor windows, not your spend · live checks are off (turn on below)',
    'limits.refresh': 'Refresh',
    'limits.refreshing': 'Checking…',
    'limits.mode.left': 'Left',
    'limits.mode.used': 'Used',
    'limits.usageReset.one': '{n} Usage Reset',
    'limits.usageReset.many': '{n} Usage Resets',
    'limits.usageReset.a11yOne': '{n} Usage Reset available',
    'limits.usageReset.a11yMany': '{n} Usage Resets available',

    // Window labels. `five_hour`/`seven_day` are the two known Claude keys and
    // Codex classifies by duration; per-model windows are discovered from the
    // response's own `seven_day_*` keys, never a fixed list.
    'limits.win.session': 'Session',
    'limits.win.weekly': 'Weekly',
    'limits.win.weeklySub': 'Weekly',
    'limits.win.other': '{n} window',
    // Grok's bar meters a shared credit pool rather than a rate-limit window:
    // same geometry, different quantity, so the label says which (#126).
    'limits.win.weeklyCredits': 'Weekly credits',
    'limits.win.monthlyCredits': 'Monthly credits',

    // Pools. Antigravity meters two shared pools over the same two durations,
    // so the pool is part of the row label rather than a second card.
    'limits.pool.gemini': 'Gemini',
    'limits.pool.other': 'Other models',

    'limits.pctLeft': '{pct}% left',
    'limits.pctUsed': '{pct}% used',
    'limits.resetsIn': 'Resets in {t}',
    'limits.tickTitle': 'now — {t} until reset',
    'limits.spent': 'used up · resets in {t}',
    // A figure the desktop app's history carried (ADR-0027) names no reset at
    // all. The slot shows `-` there: the same mark on every surface, so the
    // page and the tray panel never answer one window two ways. A dash and not
    // a digit, because the slot it fills otherwise reads "Resets in 5d 2h" —
    // a numeral there reads as a countdown that reached zero rather than as
    // the absence of one.
    //
    // `resetUnknown` is the ONLY place the mark is spelt. The used-up line
    // takes it as `{mark}` rather than repeating the glyph, so changing the
    // mark stays a one-line edit per locale and the two can never disagree.
    'limits.resetUnknown': '-',
    'limits.spentUnknown': 'used up · {mark}',

    // "updated", not "checked": Claude's statusline tap records on the live
    // channel without a check, and goes on doing so with live checks off.
    'limits.checkedNow': 'updated just now',
    'limits.checkedAgo': 'updated {t} ago',
    // The card's one freshness line names the channel of the newest figure it
    // draws, and a desktop figure came from the app rather than from a check.
    'limits.desktopNow': 'from the {label} desktop app · just now',
    'limits.desktopAgo': 'from the {label} desktop app · {t} ago',
    'limits.observedAgo': 'from your logs · last request {t} ago',
    'limits.observedOld': 'no requests in {t} — figures are that old',

    'limits.signedOut': 'Sign-in unavailable',
    'limits.signedOutHint':
      'Run {cli} once to sign in or renew it, or check where {cli} stores its sign-in, then check again.',
    // The same trouble, shrunk to one line, on a card whose bars are still
    // drawing from the desktop app: the sign-in is broken, the figures are not.
    'limits.liveUnavailableNote':
      'Live check unavailable · run {cli} once to sign in, or keep using the {label} desktop app',
    'limits.checkAgain': 'Check again',
    'limits.error': "Couldn't check",
    'limits.retry': 'Retry',
    'limits.nothingRecorded': 'No {label} activity recorded yet',
    'limits.nothingRecordedHint': 'Readings appear the first time a scan finds a request.',

    // The opt-in is the disclosure surface: it states exactly what
    // enabling does before any credential is read.
    'limits.optinTitle': 'See how much of your plan is left',
    // Tool names stay general rather than listed: a list would rot. Copilot is
    // named because its check can use a sign-in that no AI tool stored, and Grok
    // below because its check can cost the sign-in (ADR-0019).
    'limits.optinBody':
      "Each card shows a vendor window — how much of it is used and when it resets. Checking live keeps them current: TokenLedger reads the sign-ins your AI tools already store for you (for Copilot, also the GitHub CLI's or a GitHub token in your environment) and asks each vendor — read-only — how much of each window you've used.",
    // The old promise ("never changed, refreshed, or sent anywhere else") could
    // not survive the Google exchange (ADR-0020), so it is reframed to what is
    // actually true: the *saved* sign-in is untouched, and the disposable pass
    // the vendor's own client mints constantly is used once and never kept.
    'limits.optinBounds':
      'Only when you open or refresh this page or the Menu Bar Extra panel — never on a timer. Your saved sign-in is never changed, and never sent anywhere but the vendor it belongs to. Some tools need a fresh access pass first; TokenLedger gets one the way the tool itself does, uses it once, and never keeps it. After that, Grok may ask you to sign in again. You can turn this off here at any time.',
    'limits.optinButton': 'Enable live limit checks',
    // What stands in the disclosure's place once it is accepted.
    'limits.optoutNote': 'Live checks run when you open or refresh this page or the Menu Bar Extra panel.',
    'limits.optoutButton': 'Turn off live limit checks',

    // ── the evidence line ──
    // The approximation marker is NOT in these templates. "≈" is drawn beside
    // the figure for the eye and "approximately" is read out in its place, so a
    // template that baked in either would leave one audience without it. Each
    // language decides where the marked figure sits by placing {tokens}.
    'limits.est.approx': 'approximately',
    'limits.est.left': '{tokens} tokens left',
    'limits.est.used': '{tokens} tokens used',
    'limits.est.perPct': '{tokens} / 1%',
    'limits.est.originOne': 'from {n} consistent completed window',
    'limits.est.originMany': 'from {n} consistent completed windows',
    'limits.est.infoLabel': 'About this estimate',
    // The spec's approved copy closes "It is not the vendor's token quota." That
    // word is barred from this module (strings.test.ts) as a synonym CONTEXT.md
    // rejects. "token limit" cannot stand in for it either — a Limit is exactly
    // what this estimate measures, so denying being one would contradict the row
    // it sits under. CONTEXT.md's own entry for Limit Token Estimate supplies the
    // shape ("never a vendor-reported token quota"); "figure" carries it without
    // reaching for a glossary term that means something else here.
    'limits.est.explanation':
      'Approximation from matching token use across consistent completed Limit windows. Local equivalent at 100%: approximately {total} tokens. It is not a vendor-reported token figure.',

    // Withheld states: a neutral title and the one fact behind it. No withheld
    // state may show a figure — not a prior estimate, not a diagnostic one —
    // anywhere a person or a screen reader could reach.
    'limits.est.gathering': 'Not enough data',
    'limits.est.gatheringDetail': '{n} of 3 recent completed windows collected',
    'limits.est.unstable': 'Estimate withdrawn',
    'limits.est.unstableDetail': 'Recent local history does not form one consistent evidence set',
    'limits.est.stale': 'Estimate out of date',
    'limits.est.staleDetail': 'Fewer than 3 qualifying completed windows remain recent',
    'limits.est.blocked': 'Estimate unavailable',
    'limits.est.blockedDetail':
      'Matching local Usage Records or Source completeness cannot be verified',

    'limits.t.d': '{n}d',
    'limits.t.h': '{n}h',
    'limits.t.m': '{n}m',
  },
  'zh-Hant': {
    'limits.title': '限額',
    'limits.note': '供應商的用量窗口，並非你的花費 · 即時查詢已啟用（可在下方停用）',
    'limits.noteOff': '供應商的用量窗口，並非你的花費 · 即時查詢未啟用（可在下方啟用）',
    'limits.refresh': '重新查詢',
    'limits.refreshing': '查詢中…',
    'limits.mode.left': '剩餘',
    'limits.mode.used': '已用',
    'limits.usageReset.one': '{n} 次用量重置',
    'limits.usageReset.many': '{n} 次用量重置',
    'limits.usageReset.a11yOne': '可用的用量重置：{n} 次',
    'limits.usageReset.a11yMany': '可用的用量重置：{n} 次',

    'limits.win.session': '時段',
    'limits.win.weekly': '每週',
    'limits.win.weeklySub': '每週',
    'limits.win.other': '{n} 窗口',
    'limits.win.weeklyCredits': '每週額度',
    'limits.win.monthlyCredits': '每月額度',

    'limits.pool.gemini': 'Gemini',
    'limits.pool.other': '其他模型',

    'limits.pctLeft': '剩 {pct}%',
    'limits.pctUsed': '已用 {pct}%',
    'limits.resetsIn': '{t}後重置',
    'limits.tickTitle': '現在 — 距重置還有 {t}',
    'limits.spent': '已用盡 · {t}後重置',
    'limits.resetUnknown': '-',
    'limits.spentUnknown': '已用盡 · {mark}',

    'limits.checkedNow': '剛剛更新',
    'limits.checkedAgo': '{t}前更新',
    'limits.desktopNow': '來自 {label} 桌面版 · 剛剛',
    'limits.desktopAgo': '來自 {label} 桌面版 · {t}前',
    'limits.observedAgo': '來自本機日誌 · 最後請求於 {t}前',
    'limits.observedOld': '{t}沒有請求 — 數字也是那時的',

    'limits.signedOut': '無法使用登入',
    'limits.signedOutHint':
      '請執行一次 {cli} 以登入或更新登入狀態，或檢查 {cli} 將登入資料儲存在哪裡，然後再查詢一次。',
    'limits.liveUnavailableNote':
      '無法即時查詢 · 請執行一次 {cli} 登入，或繼續使用 {label} 桌面版',
    'limits.checkAgain': '再查詢',
    'limits.error': '查詢失敗',
    'limits.retry': '重試',
    'limits.nothingRecorded': '尚未記錄到 {label} 的活動',
    'limits.nothingRecordedHint': '掃描第一次找到請求時就會出現讀數。',

    'limits.optinTitle': '看看方案還剩多少',
    'limits.optinBody':
      '每張卡是一個供應商窗口——用了多少、幾時重置。即時查詢讓數字保持最新：TokenLedger 會讀取你的 AI 工具已為你儲存的登入（查詢 Copilot 時，還可能讀取 GitHub CLI 的登入或環境變數中的 GitHub token），以唯讀方式向各自的供應商查詢各窗口的使用量。',
    'limits.optinBounds':
      '只在你開啟此頁或選單列輔助程式的面板，或在其中一處重新整理時查詢——絕不定時輪詢。你儲存的登入不會被修改，也不會傳送到它所屬供應商以外的任何地方。有些工具需要先換取臨時通行證；TokenLedger 會以該工具本身的做法換取一次，用完即棄，絕不保留。Grok 之後可能會要求你重新登入。你可以隨時在此頁停用。',
    'limits.optinButton': '啟用即時限額查詢',
    'limits.optoutNote': '開啟此頁或選單列輔助程式的面板，或在其中一處重新整理時，就會即時查詢。',
    'limits.optoutButton': '停用即時限額查詢',

    // The evidence line, in the spec's approved Traditional Chinese. The count
    // has no plural to inflect, so both origin keys carry the one phrase.
    // The explanation closes by denying a vendor-reported *figure* (數字),
    // mirroring the English rewording: 限額 is the domain word for Limit, so
    // 「這不是…token 限額」 denied the very thing the row measures — and read as
    // the barred quota sense besides (strings.test.ts pins both).
    'limits.est.approx': '約',
    'limits.est.left': '剩餘 {tokens} 個 token',
    'limits.est.used': '已用 {tokens} 個 token',
    'limits.est.perPct': '{tokens} / 1%',
    'limits.est.originOne': '根據 {n} 個一致的已完成時段',
    'limits.est.originMany': '根據 {n} 個一致的已完成時段',
    'limits.est.infoLabel': '關於這個估算',
    'limits.est.explanation':
      '根據多個一致且已完成限額時段的相符 token 用量作近似估算。本機 100% 等值：約 {total} 個 token。這不是供應商回報的 token 數字。',

    'limits.est.gathering': '資料不足',
    'limits.est.gatheringDetail': '最近需要 3 個時段，目前有 {n} 個',
    'limits.est.unstable': '估算已撤回',
    'limits.est.unstableDetail': '最近的本機歷史並不一致',
    'limits.est.stale': '估算已過期',
    'limits.est.staleDetail': '最近仍合資格的已完成時段少於 3 個',
    'limits.est.blocked': '無法估算',
    'limits.est.blockedDetail': '無法驗證相符的本機用量或來源完整性',

    'limits.t.d': '{n} 天',
    'limits.t.h': '{n} 小時',
    'limits.t.m': '{n} 分鐘',
  },
};
