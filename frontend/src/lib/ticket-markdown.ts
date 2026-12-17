/**
 * Pure parser splitting a single unified ticket Markdown document into:
 * - Layer 0 (scannable in < 10 s): Constaté/Aujourd'hui, Attendu/Souhaité, À arbitrer.
 * - Layer 1 (folded by default, 100% preserved for devs & AI agents):
 *   Détails (single Markdown block), Demande d'origine, Contexte technique.
 *
 * Backward-compatible with legacy HelmAI / SqareX / Baaton tickets (`## Où`,
 * `## Problème`, `## Besoin`, `## Précisions`, `## Impact`, `## Étapes…`,
 * `## Informations manquantes`, `--- Signalé via…`). Free-form Markdown without
 * these markers sets `isStructured = false` and renders verbatim.
 */

export interface ParsedTicketMarkdown {
  isStructured: boolean;
  currentLabel: string;
  currentText: string;
  expectedLabel: string;
  expectedText: string;
  topExtraMarkdown: string;
  openQuestions: string[];
  detailsMarkdown: string;
  detailsCount: number;
  sourceMarkdown: string;
  contextMarkdown: string;
}

const ARBITRER_RE = /^##\s+(?:à\s+arbitrer|a\s+arbitrer)\s*$/i;
const DETAILS_RE =
  /^##\s+(?:d[ée]tails?(?:\s+de\s+la\s+demande)?|dossier\s+technique.*|sp[ée]cification.*|pr[ée]cisions|impact|[ée]tapes.*|reproduction|parcours|v[ée]rifications.*|informations?\s+manquantes|crit[èe]res?\s+d['’]acceptation|solution.*|probl[èe]me|contexte\s*&\s*constat)\s*$/i;
const LEGACY_TOP_HEADING_RE = /^##\s+(?:o[ùu]|probl[èe]me|besoin|question)\s*$/i;
const SOURCE_RE = /^##\s+demande\s+d['’]origine.*$/i;
const CONTEXT_RE = /^##\s+contexte(?:\s+technique|\s*\(ajout[ée].*)?\s*$/i;
const FOOTER_SIG_RE = /^signal[ée]\s+via\s+l['’]assistant/i;
const CUR_LINE_RE = /^\*\*(Constat[ée]|Aujourd['’]hui)\*\*\s*[—–:-]\s*(.+)$/i;
const EXP_LINE_RE = /^\*\*(Attendu|Souhait[ée])\*\*\s*[—–:-]\s*(.+)$/i;
const NON_PRECISE_RE = /^non\s+pr[ée]cis[ée]\.?$/i;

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
    detailsMarkdown: '',
    detailsCount: 0,
    sourceMarkdown: '',
    contextMarkdown: '',
  };
  if (!input) return empty;

  const lines = input.split('\n');
  let currentLabel = 'Constaté';
  let currentText = '';
  let expectedLabel = 'Attendu';
  let expectedText = '';
  const topExtra: string[] = [];
  const openQuestions: string[] = [];
  const detailLines: string[] = [];
  const sourceLines: string[] = [];
  const contextLines: string[] = [];

  type Bucket = 'top' | 'arbitrer' | 'details' | 'source' | 'context';
  let bucket: Bucket = 'top';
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
        inLegacyWhere = false;
        continue;
      }
    }

    if (SOURCE_RE.test(trimmed)) {
      bucket = 'source';
      inLegacyWhere = false;
      continue;
    }
    if (CONTEXT_RE.test(trimmed)) {
      bucket = 'context';
      inLegacyWhere = false;
      continue;
    }
    if (ARBITRER_RE.test(trimmed)) {
      bucket = 'arbitrer';
      inLegacyWhere = false;
      continue;
    }
    if (trimmed.startsWith('## ')) {
      inLegacyWhere = false;
      if (/^##\s+o[ùu]\s*$/i.test(trimmed)) {
        inLegacyWhere = true;
        bucket = 'top';
        continue;
      }
      if (LEGACY_TOP_HEADING_RE.test(trimmed) && !currentText && !expectedText) {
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
      if (mCur && !currentText) {
        currentLabel = mCur[1];
        currentText = mCur[2].trim();
        continue;
      }
      if (mExp && !expectedText) {
        expectedLabel = mExp[1];
        expectedText = mExp[2].trim();
        continue;
      }
      if (trimmed) {
        topExtra.push(line);
      }
    } else if (bucket === 'arbitrer') {
      const mBullet = trimmed.match(/^[-*]\s+(.+)$/);
      if (mBullet) {
        openQuestions.push(mBullet[1].trim());
      } else if (trimmed) {
        openQuestions.push(trimmed);
      }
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

  // Strip empty legacy sections like `### Impact\nNon précisé`
  const cleanedDetails = detailLines
    .join('\n')
    .replace(/###\s+Impact\n+Non\s+pr[ée]cis[ée]\.?\n*/gi, '')
    .trim();

  const detailsCount = cleanedDetails
    ? cleanedDetails
        .split('\n')
        .filter((l) => /^\s*(?:[-*]|\d+\.|\*\*(?:Impact|Emplacement)\*\*)/.test(l)).length || 1
    : 0;

  const sourceMarkdown = sourceLines.join('\n').trim();
  const contextMarkdown = contextLines.join('\n').trim();
  const topExtraMarkdown = topExtra.join('\n').trim();

  const hasContrast = Boolean(currentText || expectedText);
  const hasCollapsible = Boolean(cleanedDetails || sourceMarkdown || contextMarkdown);
  const isStructured = hasContrast || (hasCollapsible && Boolean(topExtraMarkdown || openQuestions.length));

  return {
    isStructured,
    currentLabel,
    currentText,
    expectedLabel,
    expectedText,
    topExtraMarkdown,
    openQuestions,
    detailsMarkdown: cleanedDetails,
    detailsCount,
    sourceMarkdown,
    contextMarkdown,
  };
}
