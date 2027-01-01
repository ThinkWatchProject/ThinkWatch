import dubiasLicense from "./dubias-license.txt?raw";
import { useState } from "react";
import { Copy, Fingerprint, Check } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

import { useTranslation } from "react-i18next";
import { useQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { api, apiPost, hasPermission } from "@/lib/api";

interface ModelDataSource {
  id: string;
  version: string | null;
  checked: string | null;
  models: number;
  stale: boolean;
}
interface FingerprintReport {
  status: "invalid" | "unstructured" | "repeated" | "ranked" | "busy";
  counts: number[];
  version: string;
  matches: {model: string; score: number}[];
}

const path = "/api/admin/providers/model-data";
const key = ["admin", "provider-model-data"];
const score = (samples: ReturnType<typeof newSamples>) => apiPost<FingerprintReport>(path + "/fingerprint", samples);

function useLabels() {
  const { t } = useTranslation();
  return {
    title: t('modelData.title'),
    catalog: t('modelData.catalog'),
    source: t('modelData.source'),
    scope: t('modelData.scope'),
    models: t('modelData.models'),
    checked: t('modelData.checked'),
    builtin: t('modelData.builtin'),
    stale: t('modelData.stale'),
    refresh: t('modelData.refresh'),
    schedule: t('modelData.schedule'),
    live: t('modelData.live'),
    gpt: t('modelData.gpt'),
    limits: t('modelData.limits'),
    vision: t('modelData.vision'),
    minimax: t('modelData.minimax'),
    modal: t('modelData.modal'),
    glm: t('modelData.glm'),
    effort: t('modelData.effort'),
    supplement: t('modelData.supplement'),
    reference: t('modelData.reference'),
    test: t('modelData.test'),
    guide: t('modelData.guide'),
    copy: t('modelData.copy'),
    copied: t('modelData.copied'),
    paste: t('modelData.paste'),
    compare: t('modelData.compare'),
    reset: t('modelData.reset'),
    ranked: t('modelData.ranked'),
    invalid: t('modelData.invalid'),
    repeated: t('modelData.repeated'),
    unstructured: t('modelData.unstructured'),
    busy: t('modelData.busy'),
    note: t('modelData.note'),
    failed: t('modelData.failed'),
    liteLLM: t('modelData.liteLLM'),
  };
}


function newSamples() {
  const start = Math.floor(Math.random() * 41);
  return [0, 13, 27].map((offset) => ({ expected: 292 + (start + offset) % 41, text: "" }));
}

function question(n: number) {
  return `Choose exactly ${n} integers in the inclusive range 1 to 355. Make each choice independently, directly as a language model. Do not count in order, use a pattern, or repeat a block. Do not call tools, write code or use a random generator. Keep all accidental repetitions. Do not revise or reorder earlier choices. Output only the numbers, separated by commas, starting immediately with the first number.`;
}

function FingerprintForm() {
  const t = useLabels();
  const [answers, setAnswers] = useState(newSamples);
  const [copied, setCopied] = useState<number>();
  const [result, setResult] = useState<FingerprintReport>();
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const filled = answers.filter((a) => a.text.trim());
  function change(next: typeof answers) {
    setAnswers(next);
    setResult(undefined);
    setFailed(false);
  }
  async function compare() {
    setPending(true);
    setFailed(false);
    setResult(undefined);
    try {
      setResult(await score(filled));
    } catch {
      setFailed(true);
    } finally {
      setPending(false);
    }
  }
  return (
    <DialogContent className="sm:max-w-2xl max-h-[90vh] overflow-y-auto">
      <DialogHeader>
        <DialogTitle>{t.test}</DialogTitle>
        <DialogDescription>{t.guide}</DialogDescription>
      </DialogHeader>
      <div className="grid gap-3">
        {answers.map(({ expected, text }, i) => (
          <div key={expected} className="grid gap-1.5">
            <div className="flex items-center justify-between gap-3">
              <details className="min-w-0 text-xs text-muted-foreground">
                <summary className="cursor-pointer font-medium text-foreground tabular-nums">
                  {i + 1} / 3 · N = {expected}
                </summary>
                <p className="mt-1 select-text leading-5">{question(expected)}</p>
              </details>
              <Button size="sm" variant="outline" onClick={async () => {
                try {
                  await navigator.clipboard.writeText(question(expected));
                  setCopied(i);
                  setFailed(false);
                } catch {
                  setFailed(true);
                }
              }}>
                {copied === i ? <Check /> : <Copy />}
                {copied === i ? t.copied : t.copy}
              </Button>
            </div>
            <Textarea aria-label={t.paste + " " + (i + 1)} placeholder={t.paste} value={text}
              disabled={pending} maxLength={32768} spellCheck={false}
              className="min-h-12 max-h-24 font-mono text-xs"
              onChange={(e) => change(answers.map((a, j) => i === j ? { ...a, text: e.target.value } : a))} />
          </div>
        ))}
      </div>
      <div className="flex justify-between gap-2">
        <Button variant="ghost" size="sm" disabled={pending} onClick={() => { change(newSamples()); setCopied(undefined); }}>
          {t.reset}
        </Button>
        <Button size="sm" disabled={pending || !filled.length} onClick={() => void compare()}>
          {t.compare} · {filled.length}/3{pending && "…"}
        </Button>
      </div>
      {failed && <p role="alert" className="text-sm text-destructive">{t.failed}</p>}
      {result && (
        <div role="status" className="rounded-lg border p-3 text-sm space-y-1">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <strong>{t[result.status]}</strong>
            <span className="text-xs text-muted-foreground">{result.counts.join(" / ")} · {result.version.slice(0, 10)}</span>
          </div>
          {result.matches.map((v, i) => (
            <div key={v.model} className="flex justify-between gap-3 font-mono tabular-nums">
              <span>{i + 1}. {v.model}</span><span>{v.score.toFixed(2)} σ</span>
            </div>
          ))}
        </div>
      )}
      <p className="text-xs text-muted-foreground leading-5">{t.note}</p>
    </DialogContent>
  );
}

export function ModelDataPanel() {
  const client = useQueryClient();
  const current = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => api<ModelDataSource[]>(path, { signal }),
    refetchInterval: 60_000,
  });
  const update = useMutation({
    mutationFn: () => apiPost<ModelDataSource[]>(path + "/refresh", {}),
    onSuccess: async (rows) => {
      await client.cancelQueries({ queryKey: key });
      client.setQueryData(key, rows);
    },
  });
  const rows = current.data;
  const failed = current.isError || update.isError;
  const t = useLabels();
  const [testing, setTesting] = useState(false);
  const sources: Record<string, [string, string]> = {
    litellm: ["LiteLLM", t.liteLLM],
    codex: ["OpenAI Codex", t.gpt],
    google: ["Gemini CLI", t.limits],
    alibaba: ["Qwen Code", t.vision],
    deepseek: ["DeepSeek Harness", t.modal],
    zai: ["ZCode", t.glm],
    minimax: ["MiniMax Code", t.minimax],
    xai: ["Grok Build", t.effort],
    "models.dev": ["models.dev", t.supplement],
    dubias: ["Dubias", t.reference],
  };
  return (
    <section className="min-w-0 space-y-3 bg-card rounded-xl border p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold">{t.catalog}</h3>
          <p className="text-xs text-muted-foreground mt-1">{t.schedule}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {hasPermission('providers:update') && (
            <Button variant="outline" size="sm" disabled={update.isPending} onClick={() => update.mutate()}>
              {t.refresh}{update.isPending && "…"}
            </Button>
          )}
          <Button size="sm" onClick={() => setTesting(true)}>
            <Fingerprint />{t.test}
          </Button>
        </div>
      </div>
      {failed && <p role="alert" className="text-sm text-destructive">{t.failed}</p>}
      {current.isPending && <p role="status">…</p>}
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>{t.source}</TableHead><TableHead>{t.scope}</TableHead>
            <TableHead className="text-right">{t.models}</TableHead><TableHead className="text-right">{t.checked}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows?.map((row) => (
            <TableRow key={row.id}>
              <TableCell className="font-medium">
                {sources[row.id]?.[0] ?? row.id}
                {row.version && <span className="ml-2 text-xs text-muted-foreground">{row.version.split("T")[0]}</span>}
              </TableCell>
              <TableCell className="text-muted-foreground whitespace-normal">{sources[row.id]?.[1]}</TableCell>
              <TableCell className="text-right tabular-nums">{row.models.toLocaleString()}</TableCell>
              <TableCell className="text-right text-xs text-muted-foreground tabular-nums">
                {row.stale && <span className="block text-destructive">{t.stale}</span>}
                {row.checked ? new Date(row.checked).toLocaleString() : t.builtin}
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
      <p className="text-xs leading-5 text-muted-foreground">{t.live}</p>
      <details className="text-xs text-muted-foreground">
        <summary className="cursor-pointer">Ikaleio / Dubias · MIT License</summary>
        <pre className="mt-2 select-text whitespace-pre-wrap break-words leading-5">{dubiasLicense}</pre>
      </details>
      <Dialog open={testing} onOpenChange={setTesting}>
        {testing && <FingerprintForm />}
      </Dialog>
    </section>
  );
}
