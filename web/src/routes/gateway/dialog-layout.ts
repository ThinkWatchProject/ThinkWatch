// The body is the only scrolling region, including when the form contains extra rows.
export const dialogLayout = {
  shell: 'flex max-h-[min(90dvh,760px)] flex-col gap-0 overflow-clip p-0 sm:max-w-[min(900px,calc(100%-2rem))]',
  header: 'shrink-0 gap-1 border-b px-4 py-3.5 pr-12 text-left sm:px-5 sm:pr-12',
  body: 'relative min-h-0 overflow-y-auto overscroll-contain px-4 py-4 sm:px-5',
  columns: 'grid items-start gap-4 md:grid-cols-[minmax(0,1.65fr)_minmax(0,1fr)]',
  main: 'min-w-0 space-y-3',
  rail: 'min-w-0 space-y-3 rounded-lg border bg-muted/30 p-3',
  footer: 'shrink-0 flex-row flex-wrap items-center justify-end gap-2 border-t px-4 py-2.5 sm:px-5',
};
