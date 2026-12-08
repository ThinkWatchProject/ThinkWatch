import { useState, type FormEvent } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import { Pencil, Trash2 } from 'lucide-react';
import { toast } from 'sonner';
import { ConfirmDialog } from '@/components/confirm-dialog';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Card, CardContent } from '@/components/ui/card';
import { Checkbox } from '@/components/ui/checkbox';
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { api, apiDelete, apiPost, apiPut, hasPermission } from '@/lib/api';

const path = '/api/admin/providers/proxy-configs';
const kinds = ['socks5h', 'socks5', 'http', 'https'] as const;
type ProxyKind = (typeof kinds)[number];
const kindLabels: Record<ProxyKind, string> = {
  socks5h: 'SOCKS5h',
  socks5: 'SOCKS5',
  http: 'HTTP',
  https: 'HTTPS',
};

interface ProxyRow {
  id: string | null;
  name: string;
  kind: ProxyKind | null;
  addr: string | null;
  username: string | null;
  providers: number;
}

async function refreshProxies(queryClient: ReturnType<typeof useQueryClient>) {
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: ['admin', 'providers', 'proxy-configs'] }),
    queryClient.invalidateQueries({ queryKey: ['admin', 'providers', 'proxy-names'] }),
  ]);
}

interface ProviderProxiesProps {
  createOpen: boolean;
  onCreateOpenChange: (open: boolean) => void;
}

export function ProviderProxies({ createOpen, onCreateOpenChange }: ProviderProxiesProps) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const canManage = hasPermission('settings:write');
  const [editingProxy, setEditingProxy] = useState<ProxyRow | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<ProxyRow | null>(null);
  const proxies = useQuery({
    queryKey: ['admin', 'providers', 'proxy-configs'],
    queryFn: ({ signal }) => api<ProxyRow[]>(path, { signal }),
  });
  const remove = useMutation({
    mutationFn: (id: string) => apiDelete(`${path}/${id}`),
    onSuccess: async () => {
      setDeleteTarget(null);
      toast.success(t('common.deleteSuccess'));
      await refreshProxies(queryClient);
    },
    onError: async (error) => {
      toast.error(error.message);
      await refreshProxies(queryClient);
    },
  });

  const editorOpen = createOpen || editingProxy !== null;
  const closeEditor = () => {
    onCreateOpenChange(false);
    setEditingProxy(null);
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3">
      {proxies.isError && <Alert variant="destructive"><AlertDescription>{proxies.error.message}</AlertDescription></Alert>}
      <Card className="flex min-h-0 flex-1 flex-col gap-0 py-0">
        <CardContent className="overflow-auto p-0 [&>[data-slot=table-container]]:overflow-visible">
          {proxies.isPending ? (
            <p className="p-6 text-sm text-muted-foreground" role="status">{t('common.loading')}</p>
          ) : proxies.data?.length === 0 ? (
            <p className="p-6 text-center text-sm text-muted-foreground">{t('providers.proxies.empty')}</p>
          ) : Boolean(proxies.data?.length) && (
            <Table>
              <TableHeader className="sticky top-0 z-10 bg-card">
                <TableRow>
                  <TableHead>{t('common.name')}</TableHead>
                  <TableHead>{t('providers.type')}</TableHead>
                  <TableHead>{t('providers.proxies.address')}</TableHead>
                  <TableHead>{t('providers.proxies.assignedProviders')}</TableHead>
                  {canManage && <TableHead className="w-24" />}
                </TableRow>
              </TableHeader>
              <TableBody>
                {proxies.data?.map((proxy) => (
                  <TableRow key={proxy.name}>
                    <TableCell className="font-medium">{proxy.name}</TableCell>
                    <TableCell>{proxy.kind ? kindLabels[proxy.kind] : '—'}</TableCell>
                    <TableCell className="font-mono text-xs">
                      {proxy.addr ?? t('providers.proxies.deployment')}
                    </TableCell>
                    <TableCell>{proxy.providers}</TableCell>
                    {canManage && (
                      <TableCell>
                        {proxy.id && (
                          <div className="flex justify-end gap-1">
                            <Button variant="ghost" size="icon-sm" onClick={() => setEditingProxy(proxy)}
                              aria-label={t('providers.proxies.editNamed', { name: proxy.name })} title={t('common.edit')}>
                              <Pencil />
                            </Button>
                            <Button variant="ghost" size="icon-sm" onClick={() => setDeleteTarget(proxy)}
                              aria-label={t('providers.proxies.deleteNamed', { name: proxy.name })} title={t('common.delete')}>
                              <Trash2 />
                            </Button>
                          </div>
                        )}
                      </TableCell>
                    )}
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </CardContent>
      </Card>
      {editorOpen && <ProxyEditor proxy={editingProxy} close={closeEditor} />}
      {deleteTarget && (
        <ConfirmDialog open onOpenChange={(open) => { if (!open && !remove.isPending) setDeleteTarget(null); }}
          title={t('providers.proxies.deleteNamed', { name: deleteTarget.name })}
          description={t('providers.proxies.deleteConfirm')}
          variant="destructive" confirmLabel={t('common.delete')} loading={remove.isPending}
          onConfirm={() => { if (deleteTarget.id) remove.mutate(deleteTarget.id); }} />
      )}
    </div>
  );
}

function ProxyEditor({ proxy, close }: { proxy: ProxyRow | null; close: () => void }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const [name, setName] = useState(proxy?.name ?? '');
  const [kind, setKind] = useState<ProxyKind>(proxy?.kind ?? 'socks5h');
  const [addr, setAddr] = useState(proxy?.addr ?? '');
  const [useAuth, setUseAuth] = useState(Boolean(proxy?.username));
  const [username, setUsername] = useState(proxy?.username ?? '');
  const [password, setPassword] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const keepPassword = kind === proxy?.kind && addr.trim() === proxy.addr && username === proxy.username;

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (saving) return;
    setSaving(true);
    setError('');
    const config = {
      kind,
      addr: addr.trim(),
      auth: useAuth ? { username, password: password || null } : null,
    };
    try {
      if (proxy?.id) {
        await apiPut(`${path}/${proxy.id}`, config);
      } else {
        await apiPost(path, { ...config, name: name.trim() });
      }
      close();
      await refreshProxies(queryClient);
    } catch (err) {
      setError(err instanceof Error ? err.message : t('common.operationFailed'));
    } finally {
      setSaving(false);
    }
  }

  return (
    <Dialog open onOpenChange={(open) => { if (!open && !saving) close(); }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{proxy ? t('providers.proxies.edit') : t('providers.proxies.add')}</DialogTitle>
          <DialogDescription>{t('providers.proxies.editorHint')}</DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="space-y-4">
          <div className="space-y-2">
            <Label htmlFor="proxy-name">{t('common.name')}</Label>
            <Input id="proxy-name" value={name} readOnly={proxy !== null} required maxLength={80}
              onChange={(event) => setName(event.target.value)} />
          </div>
          <div className="space-y-2">
            <Label htmlFor="proxy-kind">{t('providers.type')}</Label>
            <Select value={kind} onValueChange={(value) => setKind(value as ProxyKind)}>
              <SelectTrigger id="proxy-kind"><SelectValue /></SelectTrigger>
              <SelectContent>
                {kinds.map((value) => (
                  <SelectItem key={value} value={value}>{kindLabels[value]}</SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <div className="space-y-2">
            <Label htmlFor="proxy-address">{t('providers.proxies.address')}</Label>
            <Input id="proxy-address" value={addr} onChange={(event) => setAddr(event.target.value)}
              placeholder="proxy.example.com:1080" required maxLength={320} />
          </div>
          <div className="flex items-center gap-2">
            <Checkbox id="proxy-auth" checked={useAuth} onCheckedChange={(checked) => setUseAuth(checked === true)} />
            <Label htmlFor="proxy-auth">{t('providers.proxies.authenticate')}</Label>
          </div>
          {useAuth && (
            <>
              <div className="space-y-2">
                <Label htmlFor="proxy-username">{t('providers.proxies.username')}</Label>
                <Input id="proxy-username" value={username} onChange={(event) => setUsername(event.target.value)} required />
              </div>
              <div className="space-y-2">
                <Label htmlFor="proxy-password">{t('auth.password')}</Label>
                <Input id="proxy-password" type="password" autoComplete="new-password" value={password}
                  required={!keepPassword} onChange={(event) => setPassword(event.target.value)}
                  placeholder={keepPassword ? t('providers.proxies.keepPassword') : undefined} />
              </div>
            </>
          )}
          {error && <Alert variant="destructive"><AlertDescription>{error}</AlertDescription></Alert>}
          <DialogFooter>
            <Button type="button" variant="outline" disabled={saving} onClick={close}>{t('common.cancel')}</Button>
            <Button type="submit" disabled={saving || !name.trim() || !addr.trim()}>
              {saving ? t('common.loading') : t('common.save')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
