import type { ReactNode } from 'react';
import {
  AlertCircle,
  AlertTriangle,
  ArrowUpRight,
  BookOpen,
  Code2,
  ImageOff,
  Info,
  Lightbulb,
  Link2,
  MessageCircleWarning,
  ShieldAlert,
} from 'lucide-react';
import type { PageBlock, PageDocument } from '../../types/pages';
import { blockedLinkReason } from '../../lib/pages/address';
import { cn } from '../../lib/utils';

/**
 * Native renderer for OMPage v1 (docs/design/pages.md §4).
 *
 * Every page string becomes a React text node. There is no `dangerouslySetInnerHTML`,
 * no remote stylesheet/script/iframe and no content fetch: unknown blocks degrade to a
 * readable "newer block" placeholder, blocked links stay inert text, and images are a
 * placeholder in v0.8 (the manifest may reference them; they are not downloaded).
 */

export interface PageRendererProps {
  document: PageDocument;
  advanced?: boolean;
  /** Same-site page link. The screen performs an explicit open (never automatic). */
  onOpenSameSite?: (path: string) => void;
  /** `om://` link to another site. The screen asks for confirmation first. */
  onOpenMeshAddress?: (address: string) => void;
  onOpenHelp?: (topic: string) => void;
  className?: string;
}

function HelpButton({ topic, onOpenHelp, children = 'Why?' }: { topic: string; onOpenHelp?: (topic: string) => void; children?: ReactNode }) {
  if (!onOpenHelp) return null;
  return (
    <button
      type="button"
      onClick={() => onOpenHelp(topic)}
      className="focus-ring inline-flex items-center gap-1 rounded text-2xs font-medium text-emerald-300/90 underline-offset-2 hover:underline"
    >
      <BookOpen className="h-3 w-3" aria-hidden="true" />
      {children}
    </button>
  );
}

const HEADING_CLASSES: Record<number, string> = {
  1: 'mt-5 text-xl font-semibold tracking-tight text-white first:mt-0',
  2: 'mt-5 text-lg font-semibold tracking-tight text-slate-100 first:mt-0',
  3: 'mt-4 text-[15px] font-semibold text-slate-200 first:mt-0',
  4: 'mt-4 text-[13px] font-semibold uppercase tracking-[0.08em] text-slate-400 first:mt-0',
};

const CALLOUT_STYLES = {
  info: {
    wrapper: 'border-sky-400/20 bg-sky-400/[0.06]',
    icon: 'text-sky-300',
    title: 'text-sky-100',
    text: 'text-sky-100/80',
    Icon: Info,
  },
  tip: {
    wrapper: 'border-emerald-400/20 bg-emerald-400/[0.06]',
    icon: 'text-emerald-300',
    title: 'text-emerald-100',
    text: 'text-emerald-100/80',
    Icon: Lightbulb,
  },
  warning: {
    wrapper: 'border-amber-400/25 bg-amber-400/[0.07]',
    icon: 'text-amber-300',
    title: 'text-amber-100',
    text: 'text-amber-100/85',
    Icon: AlertTriangle,
  },
} as const;

export function PageRenderer({
  document,
  advanced = false,
  onOpenSameSite,
  onOpenMeshAddress,
  onOpenHelp,
  className,
}: PageRendererProps) {
  const unknownTotal = document.unknownBlocks;
  const unknownOrdinal = new Map<number, number>();
  let seenUnknown = 0;
  document.blocks.forEach((block, index) => {
    if (block.type === 'unknown') {
      seenUnknown += 1;
      unknownOrdinal.set(index, seenUnknown);
    }
  });

  return (
    <article
      className={cn('om-page mx-auto w-full max-w-2xl px-4 py-5 sm:px-6', className)}
      aria-label="Mesh page"
      data-page-version={document.v}
    >
      {unknownTotal > 0 ? (
        <div
          role="status"
          className="mb-4 flex flex-wrap items-center gap-2 rounded-xl border border-violet-400/25 bg-violet-400/[0.07] px-3 py-2 text-2xs text-violet-100/90"
        >
          <SpanIcon Icon={MessageCircleWarning} />
          <p className="min-w-0 flex-1">
            {unknownTotal === 1 ? 'One part of this page' : `${unknownTotal} parts of this page`} needs a newer version of
            OpenMesh. The rest is shown normally.
          </p>
          <HelpButton topic="faq" onOpenHelp={onOpenHelp}>
            Why?
          </HelpButton>
        </div>
      ) : null}

      <div className="space-y-3.5">
        {document.blocks.map((block, index) => (
          <RenderedBlock
            key={index}
            block={block}
            advanced={advanced}
            unknownOrdinal={unknownOrdinal.get(index) ?? null}
            unknownTotal={unknownTotal}
            onOpenSameSite={onOpenSameSite}
            onOpenMeshAddress={onOpenMeshAddress}
            onOpenHelp={onOpenHelp}
          />
        ))}
      </div>

      {document.blocks.length === 0 ? (
        <p className="rounded-xl border border-white/[0.07] bg-white/[0.02] px-4 py-6 text-center text-xs text-slate-500">
          This page has no content yet.
        </p>
      ) : null}

      {advanced && (document.truncatedFields > 0 || document.sanitizedFields > 0 || document.invalidBlocks > 0) ? (
        <p className="mt-6 border-t border-white/[0.06] pt-3 font-mono text-3xs leading-relaxed text-slate-600">
          {document.invalidBlocks} unreadable block{document.invalidBlocks === 1 ? '' : 's'} ·{' '}
          {document.truncatedFields} shortened field{document.truncatedFields === 1 ? '' : 's'} ·{' '}
          {document.sanitizedFields} cleaned field{document.sanitizedFields === 1 ? '' : 's'}
        </p>
      ) : null}
    </article>
  );
}

function SpanIcon({ Icon }: { Icon: typeof Info }) {
  return <Icon className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />;
}

function RenderedBlock({
  block,
  advanced,
  unknownOrdinal,
  unknownTotal,
  onOpenSameSite,
  onOpenMeshAddress,
  onOpenHelp,
}: {
  block: PageBlock;
  advanced: boolean;
  unknownOrdinal: number | null;
  unknownTotal: number;
  onOpenSameSite?: (path: string) => void;
  onOpenMeshAddress?: (address: string) => void;
  onOpenHelp?: (topic: string) => void;
}) {
  // Runtime junk (corrupted persisted cache, a newer block shape) falls through to
  // the same placeholder instead of throwing: the renderer never crashes a page.
  switch (block.type) {
    case 'heading': {
      const Tag = (`h${Math.min(4, Math.max(1, block.level)) + 1}` as 'h2' | 'h3' | 'h4' | 'h5');
      return <Tag className={HEADING_CLASSES[block.level] ?? HEADING_CLASSES[2]}>{block.text}</Tag>;
    }
    case 'paragraph':
      return <p className="whitespace-pre-line break-words text-[13px] leading-relaxed text-slate-300">{block.text}</p>;
    case 'list':
      return block.variant === 'number' ? (
        <ol className="ml-5 list-decimal space-y-1 text-[13px] leading-relaxed text-slate-300 marker:text-slate-500">
          {block.items.map((item, index) => (
            <li key={index} className="break-words pl-1">
              {item}
            </li>
          ))}
        </ol>
      ) : (
        <ul className="ml-5 list-disc space-y-1 text-[13px] leading-relaxed text-slate-300 marker:text-slate-500">
          {block.items.map((item, index) => (
            <li key={index} className="break-words pl-1">
              {item}
            </li>
          ))}
        </ul>
      );
    case 'quote':
      return (
        <blockquote className="border-l-2 border-emerald-400/35 pl-3.5">
          <p className="whitespace-pre-line break-words text-[13px] italic leading-relaxed text-slate-300">{block.text}</p>
          {block.attribution ? (
            <footer className="mt-1 text-2xs text-slate-500">— {block.attribution}</footer>
          ) : null}
        </blockquote>
      );
    case 'code':
      return (
        <div className="overflow-hidden rounded-xl border border-white/[0.07] bg-ink-950/70">
          <div className="flex items-center gap-2 border-b border-white/[0.06] px-3 py-1.5 text-3xs text-slate-500">
            <Code2 className="h-3 w-3" aria-hidden="true" />
            <span className="font-mono">{block.lang || 'code'}</span>
            <span className="ml-auto">plain text · never run</span>
          </div>
          <pre className="overflow-x-auto px-3 py-2.5 font-mono text-[11.5px] leading-relaxed text-slate-300">
            <code>{block.text}</code>
          </pre>
        </div>
      );
    case 'table':
      return (
        <div className="overflow-x-auto rounded-xl border border-white/[0.07]">
          <table className="w-full border-collapse text-left text-xs">
            <thead>
              <tr className="bg-white/[0.04]">
                {block.columns.map((column, index) => (
                  <th key={index} scope="col" className="whitespace-nowrap border-b border-white/[0.07] px-3 py-2 font-medium text-slate-200">
                    {column}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {block.rows.map((row, rowIndex) => (
                <tr key={rowIndex} className="odd:bg-white/[0.015]">
                  {row.map((cell, cellIndex) => (
                    <td key={cellIndex} className="border-b border-white/[0.05] px-3 py-2 align-top text-slate-400 last:border-b-0">
                      {cell}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    case 'image':
      return (
        <figure className="rounded-xl border border-white/[0.07] bg-white/[0.02] p-4">
          <div className="flex items-start gap-3">
            <span className="grid h-9 w-9 shrink-0 place-items-center rounded-lg border border-white/[0.07] bg-white/[0.03] text-slate-500">
              <ImageOff className="h-4 w-4" aria-hidden="true" />
            </span>
            <div className="min-w-0">
              <p className="text-xs font-medium text-slate-300">{block.alt}</p>
              <p className="mt-0.5 text-2xs leading-relaxed text-slate-500">
                Images are not available in this version, so nothing was downloaded.
              </p>
              {advanced ? (
                <p className="mt-1 break-all font-mono text-3xs text-slate-600">block {block.block.slice(0, 16)}…</p>
              ) : null}
              <div className="mt-1">
                <HelpButton topic="media" onOpenHelp={onOpenHelp}>
                  Why no image?
                </HelpButton>
              </div>
            </div>
          </div>
          {block.caption ? <figcaption className="mt-2 text-2xs text-slate-500">{block.caption}</figcaption> : null}
        </figure>
      );
    case 'link':
      return (
        <p className="text-[13px] leading-relaxed">
          {block.target.kind === 'same-site' ? (
            <button
              type="button"
              onClick={() => onOpenSameSite?.(block.target.kind === 'same-site' ? block.target.path : '')}
              className="focus-ring inline-flex items-center gap-1 rounded text-emerald-300 underline-offset-2 hover:text-emerald-200 hover:underline"
            >
              <Link2 className="h-3 w-3" aria-hidden="true" />
              {block.text}
            </button>
          ) : block.target.kind === 'mesh' ? (
            <button
              type="button"
              onClick={() => onOpenMeshAddress?.(block.target.kind === 'mesh' ? block.target.address : '')}
              className="focus-ring inline-flex items-center gap-1 rounded text-sky-300 underline-offset-2 hover:text-sky-200 hover:underline"
            >
              <ArrowUpRight className="h-3 w-3" aria-hidden="true" />
              {block.text}
              <span className="text-3xs text-slate-500">another mesh site</span>
            </button>
          ) : (
            <span className="inline-flex flex-wrap items-baseline gap-1.5">
              <span className="text-slate-400">{block.text}</span>
              <span className="inline-flex items-center gap-1 rounded-md border border-amber-400/20 bg-amber-400/[0.06] px-1.5 py-0.5 text-3xs text-amber-200/85">
                <ShieldAlert className="h-3 w-3" aria-hidden="true" />
                {blockedLinkReason(block.target.reason)}
              </span>
            </span>
          )}
          {block.target.kind === 'blocked' ? (
            <HelpButton topic="security" onOpenHelp={onOpenHelp}>
              Why is it blocked?
            </HelpButton>
          ) : null}
          {block.target.kind === 'blocked' && advanced ? (
            <span className="mt-1 block break-all font-mono text-3xs text-slate-600">target: {block.target.raw}</span>
          ) : null}
        </p>
      );
    case 'divider':
      return <hr className="border-white/[0.08]" />;
    case 'callout': {
      const style = CALLOUT_STYLES[block.variant] ?? CALLOUT_STYLES.info;
      const Icon = style.Icon;
      return (
        <div className={cn('flex gap-2.5 rounded-xl border p-3 text-xs leading-relaxed', style.wrapper)}>
          <Icon className={cn('mt-0.5 h-4 w-4 shrink-0', style.icon)} aria-hidden="true" />
          <div className="min-w-0">
            {block.title ? <p className={cn('mb-0.5 font-medium', style.title)}>{block.title}</p> : null}
            <p className={cn('whitespace-pre-line break-words', style.text)}>{block.text}</p>
          </div>
        </div>
      );
    }
    case 'unknown': {
      const ordinal = unknownOrdinal ?? 1;
      return (
        <div
          role="note"
          className="rounded-xl border border-dashed border-violet-400/30 bg-violet-400/[0.045] px-3.5 py-3"
        >
          <div className="flex items-center gap-2 text-2xs font-medium text-violet-200">
            <MessageCircleWarning className="h-3.5 w-3.5" aria-hidden="true" />
            Newer block {ordinal} of {Math.max(1, unknownTotal)}
          </div>
          <p className="mt-1 text-2xs leading-relaxed text-slate-400">
            This part of the page uses a block this version of OpenMesh does not support. Update the app to read it.
          </p>
          <div className="mt-1.5">
            <HelpButton topic="faq" onOpenHelp={onOpenHelp}>
              Why is this here?
            </HelpButton>
          </div>
        </div>
      );
    }
    case 'invalid':
      return (
        <div role="note" className="flex gap-2 rounded-xl border border-dashed border-white/[0.1] bg-white/[0.02] px-3 py-2.5">
          <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-slate-500" aria-hidden="true" />
          <p className="text-2xs leading-relaxed text-slate-500">
            This block could not be shown. The rest of the page still works.
          </p>
        </div>
      );
    default:
      return (
        <div role="note" className="rounded-xl border border-dashed border-violet-400/30 bg-violet-400/[0.045] px-3.5 py-3">
          <p className="text-2xs font-medium text-violet-200">Newer block</p>
          <p className="mt-1 text-2xs text-slate-400">This part of the page needs a newer version of OpenMesh.</p>
        </div>
      );
  }
}
