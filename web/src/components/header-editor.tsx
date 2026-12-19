import type { ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Plus, X } from 'lucide-react';

export interface HeaderEditorProps {
  headers: [string, string][];
  onChange: (headers: [string, string][]) => void;
  /** Placeholder for the header name input (default: "Header-Name") */
  keyPlaceholder?: string;
  /**
   * Placeholder for the header value input. A function receives the row
   * index so callers can mark individual rows (e.g. "a secret is stored,
   * leave blank to keep it") without it bleeding onto freshly added rows.
   */
  maskValues?: boolean;
  valuePlaceholder?: string | ((index: number) => string | undefined);
  heading?: string;
  description?: string;
  children?: ReactNode;
  /** Preset header buttons rendered after the "Add Header" button */
  presets?: { label: string; header: [string, string] }[];
}

export function HeaderEditor({
  headers,
  onChange,
  keyPlaceholder = 'Header-Name',
  valuePlaceholder,
  maskValues = false,
  presets,
  heading,
  description,
  children,
}: HeaderEditorProps) {
  const { t } = useTranslation();

  const updateKey = (i: number, key: string) => {
    const next = [...headers];
    next[i] = [key, headers[i][1]];
    onChange(next);
  };

  const updateValue = (i: number, value: string) => {
    const next = [...headers];
    next[i] = [headers[i][0], value];
    onChange(next);
  };

  const remove = (i: number) => {
    onChange(headers.filter((_, j) => j !== i));
  };

  const add = () => {
    onChange([...headers, ['', '']]);
  };

  const actions = (
    <div className="flex flex-wrap gap-2">
      <Button type="button" variant="outline" size="sm" onClick={add}>
        <Plus className="mr-1 h-3 w-3" />{t('providers.addHeader')}
      </Button>
      {presets?.map((preset) => (
        <Button
          key={preset.label}
          type="button"
          variant="ghost"
          size="sm"
          className="text-xs text-muted-foreground"
          onClick={() => onChange([...headers, preset.header])}
        >
          + {preset.label}
        </Button>
      ))}
    </div>
  );

  return (
    <>
      {heading && (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3 className="text-sm font-semibold">{heading}</h3>
          {actions}
        </div>
      )}
      {description && <p className="text-xs text-muted-foreground">{description}</p>}
      {children}
      {headers.map(([k, v], i) => (
        <div key={i} className="flex gap-2 items-center">
          <Input
            className="flex-1"
            placeholder={keyPlaceholder}
            value={k}
            onChange={(e) => updateKey(i, e.target.value)}
          />
          <Input
            className="flex-1"
            placeholder={
              (typeof valuePlaceholder === 'function' ? valuePlaceholder(i) : valuePlaceholder)
                ?? t('mcpServers.headerValuePlaceholder')
            }
            type={maskValues ? "password" : "text"}
            autoComplete={maskValues ? "new-password" : undefined}
            value={v}
            onChange={(e) => updateValue(i, e.target.value)}
          />
          <Button type="button" variant="ghost" size="icon-sm" onClick={() => remove(i)}>
            <X className="h-3 w-3" />
          </Button>
        </div>
      ))}
      {!heading && actions}
    </>
  );
}
