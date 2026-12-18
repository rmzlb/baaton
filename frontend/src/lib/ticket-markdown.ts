/**
 * Pure parser splitting a single unified ticket Markdown document into:
 * - Layer 0 (scannable in < 10 s): Constaté + Attendu (with line breaks & lists preserved),
 *   plus optional À arbitrer and Captures/PJ.
 * - Layer 1 (folded by default, 100% preserved for devs & AI agents):
 *   Détails & dossier dev (single Markdown block including Demande initiale at the end)
 *   and Contexte technique.
 *
 * Backward-compatible with legacy HelmAI / SqareX / Philoé / Renium / RVK / Baaton tickets
 * (`Aujourd'hui` / `Souhaité`, `## Où`, `## Problème`, `## Besoin`, `## Précisions`,
 * `## Impact`, `## Étapes…`, `## Demande d'origine`, `## Captures`, `--- Signalé via…`).
 * Free-form Markdown without these markers sets `isStructured = false` and renders verbatim.
 */

export interface TicketPoints {
  items: string[];
  ordered: boolean;
}

export interface ParsedTicketMarkdown {
  isStructured: boolean;
  currentLabel: string;
  currentText: string;
  expectedLabel: string;
  expectedText: string;
  topExtraMarkdown: string;
  openQuestions: string[];
  capturesMarkdown: string;
  detailsMarkdown: string;
  detailsCount: number;
  sourceMarkdown: string;
  contextMarkdown: string;
}

const ARBITRER_RE = /^##\s+(?:à\s+arbitrer|a\s+arbitrer)\s*$/i;
const CAPTURES_RE = /^##\s+(?:captures?(?:\s+d['’][ée]cran)?|pi[èe]ces?\s+jointes?)\s*$/i;
const DETAILS_RE =
  /^##\s+(?:d[ée]tails?(?:\s+de\s+la\s+demande)?|dossier\s+technique.*|sp[ée]cification.*|pr[ée]cisions|impact|[ée]tapes.*|reproduction|parcours|v[ée]rifications.*|informations?\s+manquantes|crit[èe]res?\s+d['’]acceptation|solution.*|probl[èe]me|contexte\s*&\s*constat)\s*$/i;
const LEGACY_TOP_HEADING_RE = /^##\s+(?:o[ùu]|probl[èe]me|besoin|question)\s*$/i;
const SOURCE_RE = /^##\s+demande\s+(?:d['’]origine|initiale).*$/i;
const CONTEXT_RE = /^##\s+contexte(?:\s+technique|\s*\(ajout[ée].*)?\s*$/i;
const FOOTER_SIG_RE = /^signal[ée]\s+via\s+l['’]assistant/i;
const CUR_LINE_RE =
  /^\*\*(Constat[ée]|Aujourd['’]hui|Actuel|Probl[èe]me)\*\*\s*(?:[—–:-]\s*(.*))?$/i;
const EXP_LINE_RE =
  /^\*\*(Attendu|Souhait[ée]|Solution)\*\*\s*(?:[—–:-]\s*(.*))?$/i;
const NON_PRECISE_RE = /^non\s+pr[ée]cis[ée]\.?$/i;

/**
 * Splits a Layer 0 text block (Constaté / Attendu) into displayable points.
 * Preserves intentional newlines and also splits legacy single-line numbered lists
 * such as `"1. Permettre... 2. Conserver..."` into properly indented lines.
 */
export function splitTicketPoints(raw: string): TicketPoints {
  const normalized = (raw ?? '').replace(/\r\n/g, '\n').trim();
  if (!normalized) return { items: [], ordered: false };

  let lines = normalized
    .split('\n')
    .map((l) => l.trim())
    .filter(Boolean);

  // Split inline numbered sequences ("1. Foo. 2. Bar.") even on legacy stored tickets.
  if (lines.length === 1 && /^\s*1\.\s+/.test(lines[0]) && /\s+2\.\s+/.test(lines[0])) {
    const parts = lines[0]
      .split(/(?:^|\s+)(?=\d+\.\s+)/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (parts.length > 1 && parts.every((p) => /^\d+\.\s+/.test(p))) {
      lines = parts;
    }
  } else if (lines.length === 1 && /\s-\s+/.test(lines[0]) && lines[0].startsWith('- ')) {
    const parts = lines[0]
      .split(/(?:^|\s+)(?=-\s+)/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (parts.length > 1) {
      lines = parts;
    }
  }

  if (lines.length > 1 && lines.every((l) => /^\d+[.)]\s+/.test(l))) {
    return {
      ordered: true,
      items: lines.map((l) => l.replace(/^\d+[.)]\s+/, '').trim()).filter(Boolean),
    };
  }

  if (lines.length > 1 && lines.every((l) => /^[-*•]\s+/.test(l))) {
    return {
      ordered: false,
      items: lines.map((l) => l.replace(/^[-*•]\s+/, '').trim()).filter(Boolean),
    };
  }

  return {
    ordered: false,
    items: lines.map((l) => l.replace(/^[-*•]\s+/, '').trim()).filter(Boolean),
  };
}

export function parseTicketMarkdown(raw: string): ParsedTicketMarkdown {
  const input = (raw ?? '').replace(/\r\n/g, '\n').trim();
  const empty: ParsedTicketMarkdown = {
    isStructured: false,
    currentLabel: 'Constaté',
    currentText: '',
    expectedLabel: 'Attendu',
    expectedText: '',
    topExtraMarkdown: '',
    openQuestions: [],
    capturesMarkdown: '',
    detailsMarkdown: '',
    detailsCount: 0,
    sourceMarkdown: '',
    contextMarkdown: '',
  };
  if (!input) return empty;

  const lines = input.split('\n');
  let currentLabel = 'Constaté';
  const currentLines: string[] = [];
  let expectedLabel = 'Attendu';
  const expectedLines: string[] = [];
  const topExtra: string[] = [];
  const openQuestions: string[] = [];
  const captureLines: string[] = [];
  const detailLines: string[] = [];
  const sourceLines: string[] = [];
  const contextLines: string[] = [];

  type Bucket = 'top' | 'arbitrer' | 'captures' | 'details' | 'source' | 'context';
  let bucket: Bucket = 'top';
  let activeTopField: 'current' | 'expected' | null = null;
  let inLegacyWhere = false;
  const legacyWhereLines: string[] = [];

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const trimmed = line.trim();

    // Detect `---` followed by `Signalé via l'assistant…` or `## Contexte`
    if (trimmed === '---') {
      const nextNonEmpty = lines.slice(i + 1).find((l) => l.trim().length > 0)?.trim() ?? '';
      if (FOOTER_SIG_RE.test(nextNonEmpty) || CONTEXT_RE.test(nextNonEmpty)) {
        bucket = 'context';
        activeTopField = null;
        inLegacyWhere = false;
        continue;
      }
    }

    if (CAPTURES_RE.test(trimmed)) {
      bucket = 'captures';
      activeTopField = null;
      inLegacyWhere = false;
      continue;
    }
    if (SOURCE_RE.test(trimmed)) {
      bucket = 'source';
      activeTopField = null;
      inLegacyWhere = false;
      continue;
    }
    if (CONTEXT_RE.test(trimmed)) {
      bucket = 'context';
      activeTopField = null;
      inLegacyWhere = false;
      continue;
    }
    if (ARBITRER_RE.test(trimmed)) {
      bucket = 'arbitrer';
      activeTopField = null;
      inLegacyWhere = false;
      continue;
    }
    if (trimmed.startsWith('## ')) {
      inLegacyWhere = false;
      activeTopField = null;
      if (/^##\s+o[ùu]\s*$/i.test(trimmed)) {
        inLegacyWhere = true;
        bucket = 'top';
        continue;
      }
      if (LEGACY_TOP_HEADING_RE.test(trimmed) && currentLines.length === 0 && expectedLines.length === 0) {
        bucket = 'top';
        continue;
      }
      if (/^##\s+d[ée]tails\s*$/i.test(trimmed)) {
        bucket = 'details';
        continue;
      }
      if (DETAILS_RE.test(trimmed) || bucket === 'details') {
        bucket = 'details';
        detailLines.push(`### ${trimmed.slice(3).trim()}`);
        continue;
      }
    }

    if (inLegacyWhere) {
      if (trimmed && !NON_PRECISE_RE.test(trimmed)) {
        legacyWhereLines.push(trimmed);
      }
      continue;
    }

    if (bucket === 'top') {
      const mCur = trimmed.match(CUR_LINE_RE);
      const mExp = trimmed.match(EXP_LINE_RE);
      if (mCur && currentLines.length === 0) {
        currentLabel = mCur[1];
        const rest = (mCur[2] ?? '').trim();
        if (rest) currentLines.push(rest);
        activeTopField = 'current';
        continue;
      }
      if (mExp && expectedLines.length === 0) {
        expectedLabel = mExp[1];
        const rest = (mExp[2] ?? '').trim();
        if (rest) expectedLines.push(rest);
        activeTopField = 'expected';
        continue;
      }
      if (!trimmed) {
        // Keep activeTopField alive only if the next non-empty line is a list item continuing it.
        const nextNonEmpty = lines.slice(i + 1).find((l) => l.trim().length > 0)?.trim() ?? '';
        if (!/^([-*•]|\d+[.)])\s+/.test(nextNonEmpty)) {
          activeTopField = null;
        }
        continue;
      }
      if (activeTopField === 'current') {
        currentLines.push(trimmed);
        continue;
      }
      if (activeTopField === 'expected') {
        expectedLines.push(trimmed);
        continue;
      }
      topExtra.push(line);
    } else if (bucket === 'arbitrer') {
      const mBullet = trimmed.match(/^[-*]\s+(.+)$/);
      if (mBullet) {
        openQuestions.push(mBullet[1].trim());
      } else if (trimmed) {
        openQuestions.push(trimmed);
      }
    } else if (bucket === 'captures') {
      captureLines.push(line);
    } else if (bucket === 'details') {
      detailLines.push(line);
    } else if (bucket === 'source') {
      sourceLines.push(line);
    } else if (bucket === 'context') {
      contextLines.push(line);
    }
  }

  if (legacyWhereLines.length > 0) {
    detailLines.unshift(`**Emplacement** — ${legacyWhereLines.join(' ')}`, '');
  }

  // Merge standalone legacy `## Demande d'origine` into the end of `detailsMarkdown`
  // so devs & AI agents get the entire spec + verbatim original request in ONE block.
  const sourceMarkdown = sourceLines.join('\n').trim();
  if (sourceMarkdown) {
    if (detailLines.length > 0) detailLines.push('');
    detailLines.push('### Demande initiale', sourceMarkdown);
  }

  // Strip empty legacy sections like `### Impact\nNon précisé`
  const cleanedDetails = detailLines
    .join('\n')
    .replace(/###\s+Impact\n+Non\s+pr[ée]cis[ée]\.?\n*/gi, '')
    .trim();

  const detailsCount = cleanedDetails
    ? cleanedDetails
        .split('\n')
        .filter((l) => /^\s*(?:[-*]|\d+\.|\*\*(?:Impact|Emplacement|Depuis)\*\*|###\s+)/.test(l)).length || 1
    : 0;

  const currentText = currentLines.join('\n').trim();
  const expectedText = expectedLines.join('\n').trim();
  const capturesMarkdown = captureLines.join('\n').trim();
  const contextMarkdown = contextLines.join('\n').trim();
  const topExtraMarkdown = topExtra.join('\n').trim();

  const hasContrast = Boolean(currentText || expectedText);
  const hasCollapsible = Boolean(cleanedDetails || contextMarkdown || capturesMarkdown);
  const isStructured = hasContrast || (hasCollapsible && Boolean(topExtraMarkdown || openQuestions.length));

  return {
    isStructured,
    currentLabel,
    currentText,
    expectedLabel,
    expectedText,
    topExtraMarkdown,
    openQuestions,
    capturesMarkdown,
    detailsMarkdown: cleanedDetails,
    detailsCount,
    sourceMarkdown,
    contextMarkdown,
  };
}
