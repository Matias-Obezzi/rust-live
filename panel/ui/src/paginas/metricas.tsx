// Consumo: CPU, memoria y red de cada parte de Rust Live, y la red de los últimos 30 minutos (bitrate, atraso,
// pérdida y saltos) para ver cuándo empezó un problema. Como panel del estudio (#panel) muestra todo junto, sin scroll.
import * as React from 'react'
import { Encabezado, Seccion } from '@/components/pagina'
import { LineChart } from '@/components/ui/line-chart'
import { Table, TableBody, TableCell, TableFooter, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { usePoll } from '@/lib/api'
import { numero } from '@/lib/formato'
import { cn } from '@/lib/utils'

interface Parte {
  nombre: string
  detalle: string
  cpu: number | null
  ram: number
  kbps: number | null
}
interface Metricas {
  partes: Parte[]
  total: { cpu: number | null; ram: number }
  pc: { cpu: number | null; ram: number; ram_total: number }
}
interface Historial {
  muestras: { t: number; in: number; perdida: number | null; d: Record<string, [number, number]> }[]
  saltos: [number, string][]
  destinos: Record<string, string>
}

const cpu = (v: number | null | undefined) => (v == null ? '…' : `${numero(v, 1)} %`)
const mb = (b: number) => (b >= 1e9 ? `${numero(b / 1e9, 1)} GB` : `${Math.round(b / 1e6)} MB`)
const red = (k: number | null | undefined) => (k == null ? '' : k >= 1000 ? `${numero(k / 1000, 1)} Mbps` : `${k} kbps`)
const hora = (t: number) => new Date(t * 1000).toLocaleTimeString('es-AR', { hour: '2-digit', minute: '2-digit' })

/** Promedia de a `paso` segundos: 30 min en 180 puntos, liviano en el panel de OBS. */
function agrupar(h: Historial, paso = 10) {
  const grupos = new Map<number, Historial['muestras']>()
  for (const m of h.muestras) {
    const k = Math.floor(m.t / paso) * paso
    grupos.set(k, [...(grupos.get(k) ?? []), m])
  }
  const prom = (xs: number[]) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null)
  return [...grupos].map(([t, ms]) => {
    const fila: Record<string, unknown> = { t: new Date(t * 1000), OBS: prom(ms.map((m) => m.in / 1000)) }
    const perdidas = ms.map((m) => m.perdida).filter((p): p is number => p != null)
    fila.perdida = prom(perdidas)
    for (const id of Object.keys(h.destinos)) {
      const vals = ms.map((m) => m.d[id]).filter(Boolean)
      if (vals.length) {
        fila[id] = prom(vals.map((v) => v[0] / 1000))
        fila[`${id}-atraso`] = Math.max(...vals.map((v) => v[1]))
      }
    }
    return fila
  })
}

function Red() {
  const { datos: h } = usePoll<Historial>('/api/red/historial', 10000)
  const filas = React.useMemo(() => (h ? agrupar(h) : []), [h])
  if (!h) return null
  const ids = Object.keys(h.destinos).filter((id) => filas.some((f) => f[id] != null))
  // cada plataforma con el mismo color en los tres gráficos; OBS con el primero
  const color = (id: string) => `var(--chart-${(Object.keys(h.destinos).indexOf(id) % 4) + 2})`
  const eje = (v: unknown) => (v instanceof Date ? hora(v.getTime() / 1000) : String(v))
  const vacio = <p className="py-8 text-center text-sm text-muted-foreground">Sin stream en los últimos 30 minutos.</p>
  return (
    <>
      <Seccion titulo="Bitrate" descripcion="Lo que entra del estudio y lo que sale a cada plataforma, cada 10 s. Si una plataforma queda abajo del estudio, la subida no le da.">
        <LineChart
            animate={false}
          data={filas}
          x="t"
          height={220}
          series={[{ key: 'OBS', label: 'Estudio', color: 'var(--chart-1)' }, ...ids.map((id) => ({ key: id, label: h.destinos[id], color: color(id) }))]}
          yFormat={(v) => `${numero(v, 1)} Mb/s`}
          xFormat={eje}
          locale="es-AR"
          empty={vacio}
        />
      </Seccion>
      <div className="grid gap-4 lg:grid-cols-2">
        <Seccion titulo="Atraso" descripcion="Segundos que cada plataforma queda atrás del vivo. A los 10 s se tira lo atrasado (un salto).">
          <LineChart
            animate={false}
            data={filas}
            x="t"
            height={180}
            series={ids.map((id) => ({ key: `${id}-atraso`, label: h.destinos[id], color: color(id) }))}
            yFormat={(v) => `${numero(v, 1)} s`}
            xFormat={eje}
            empty={vacio}
          />
        </Seccion>
        <Seccion titulo="Pérdida de paquetes" descripcion="Lo que la PC tuvo que volver a mandar (toda la PC). Con más de 0,3 % la subida se traba.">
          <LineChart
            animate={false}
            data={filas}
            x="t"
            height={180}
            series={[{ key: 'perdida', label: 'Pérdida', color: 'var(--chart-5)' }]}
            yFormat={(v) => `${numero(v, 2)} %`}
            xFormat={eje}
            empty={vacio}
          />
        </Seccion>
      </div>
      <Seccion titulo="Saltos" descripcion="Cada vez que una plataforma se atrasó 10 s y se tiró lo atrasado.">
        {h.saltos.length ? (
          <ul className="grid gap-1 text-sm sm:grid-cols-2 lg:grid-cols-3">
            {[...h.saltos].reverse().map(([t, id], i) => (
              <li key={i} className="flex gap-2">
                <span className="text-muted-foreground tabular-nums">{new Date(t * 1000).toLocaleTimeString('es-AR')}</span>
                {h.destinos[id] ?? id}
              </li>
            ))}
          </ul>
        ) : (
          <p className="text-sm text-muted-foreground">Ninguno desde que arrancó el núcleo.</p>
        )}
      </Seccion>
    </>
  )
}

/** Un gráfico sin ejes, que se estira hasta llenar su lugar. Los valores de ahora van en el título. */
function Mini({
  titulo,
  series,
  piso,
  nombres,
}: {
  titulo: string
  series: { nombre: string; color: string; datos: unknown[]; texto: (v: number) => string }[]
  /** Lo mínimo que mide de alto la escala: así el ruido no parece un problema. */
  piso: number
  /** Con el nombre de cada línea a la vista. */
  nombres?: boolean
}) {
  const tope = Math.max(piso, ...series.flatMap((s) => s.datos.filter((v): v is number => typeof v === 'number')))
  return (
    <section aria-label={titulo} className="flex min-h-0 min-w-0 flex-col">
      <div className="flex h-4 items-center gap-2 overflow-hidden whitespace-nowrap">
        <h2 className="mr-auto min-w-0 truncate font-medium">{titulo}</h2>
        {series.map((s) => {
          const v = s.datos.at(-1)
          return (
            <span key={s.nombre} title={s.nombre} className="flex shrink-0 items-center gap-1 tabular-nums">
              <span aria-hidden className="size-1.5 rounded-full" style={{ background: s.color }} />
              <span className={cn('text-muted-foreground', !nombres && 'sr-only')}>{s.nombre}</span>
              {typeof v === 'number' ? s.texto(v) : '–'}
            </span>
          )
        })}
      </div>
      <div className="relative mt-1 min-h-0 flex-1 border-b">
        <svg aria-hidden viewBox="0 0 100 100" preserveAspectRatio="none" className="absolute inset-0 size-full">
          {series.map((s) => (
            <path
              key={s.nombre}
              fill="none"
              stroke={s.color}
              strokeWidth={1.5}
              vectorEffect="non-scaling-stroke"
              d={s.datos
                .map((v, i, todos) =>
                  typeof v === 'number'
                    ? `${typeof todos[i - 1] === 'number' ? 'L' : 'M'}${(i / Math.max(1, todos.length - 1)) * 100} ${97 - (v / tope) * 94}`
                    : '',
                )
                .join('')}
            />
          ))}
        </svg>
      </div>
    </section>
  )
}

const RENGLON = 18
const GRAFICO = 56

/** Todo en el tamaño que tenga el panel: si no entran las partes, las que menos consumen van juntas. */
function Panel({ d, error }: { d?: Metricas; error: boolean }) {
  const { datos: h } = usePoll<Historial>('/api/red/historial', 10000)
  const [[ancho, alto], medir] = React.useState([innerWidth, innerHeight])
  React.useEffect(() => {
    const f = () => medir([innerWidth, innerHeight])
    addEventListener('resize', f)
    return () => removeEventListener('resize', f)
  }, [])
  // los últimos 3 minutos de CPU se juntan acá: el servidor no los guarda
  const [cpus, setCpus] = React.useState<(number | null)[][]>([])
  React.useEffect(() => {
    if (d) setCpus((c) => [...c.slice(-89), [d.pc.cpu, d.total.cpu]])
  }, [d])

  const filas = React.useMemo(() => (h ? agrupar(h) : []), [h])
  const ids = h ? Object.keys(h.destinos).filter((id) => filas.some((f) => f[id] != null)) : []
  const serie = (clave: string, nombre: string, color: string, texto: (v: number) => string) => ({ nombre, color, texto, datos: filas.map((f) => f[clave]) })
  const porDestino = (sufijo: string, texto: (v: number) => string) =>
    ids.map((id) => serie(id + sufijo, h!.destinos[id], `var(--chart-${(Object.keys(h!.destinos).indexOf(id) % 4) + 2})`, texto))
  const pct = (v: number) => `${numero(v, 1)} %`
  const cuantos = h && filas.length ? 4 : 1
  const alLado = ancho >= 460 && ancho > alto * 1.2
  // sin los márgenes ni la fila de arriba
  const libre = alto - 68
  const partesDe = (filasDeGraficos: number) => Math.floor((libre - (alLado ? 0 : filasDeGraficos * (GRAFICO + 8))) / RENGLON) - 1
  const enDos = cuantos > 1 && (alLado || (ancho >= 280 && partesDe(cuantos) < (d?.partes.length ?? 0)))
  const entran = partesDe(enDos ? cuantos / 2 : cuantos)
  const nombres = ids.length <= 2 && (ancho * (alLado ? 0.6 : 1)) / (enDos ? 2 : 1) >= 260
  const graficos = [
    <Mini
      key="cpu"
      titulo="CPU"
      nombres={nombres}
      piso={10}
      series={[
        { nombre: 'PC', color: 'var(--muted-foreground)', datos: cpus.map((c) => c[0]), texto: pct },
        { nombre: 'Rust Live', color: 'var(--chart-1)', datos: cpus.map((c) => c[1]), texto: pct },
      ]}
    />,
  ]
  if (h && cuantos > 1) {
    const mb1 = (v: number) => numero(v, 1)
    graficos.push(
      <Mini key="bitrate" titulo="Mb/s" piso={1} nombres={nombres} series={[serie('OBS', 'Estudio', 'var(--chart-1)', mb1), ...porDestino('', mb1)]} />,
      <Mini key="atraso" titulo={h.saltos.length ? `Atraso · ${h.saltos.length} ${h.saltos.length === 1 ? 'salto' : 'saltos'}` : 'Atraso'} piso={2} series={porDestino('-atraso', (v) => `${numero(v, 1)} s`)} />,
      <Mini key="perdida" titulo="Pérdida" piso={0.3} series={[serie('perdida', 'Pérdida de paquetes', 'var(--chart-5)', (v) => `${numero(v, 2)} %`)]} />,
    )
  }

  const conRed = ancho * (alLado ? 0.4 : 1) >= 250 && !!d?.partes.some((p) => p.kbps)
  let partes = d?.partes ?? []
  if (partes.length > entran) {
    const orden = [...partes].sort((a, b) => (b.cpu ?? 0) - (a.cpu ?? 0) || b.ram - a.ram)
    const resto = orden.slice(Math.max(0, entran - 1))
    const suma = (f: (p: Parte) => number | null) => resto.reduce((t, p) => t + (f(p) ?? 0), 0)
    partes = entran < 2 ? [] : [...orden.slice(0, entran - 1), { nombre: `Otras ${resto.length}`, detalle: resto.map((p) => p.nombre).join(', '), cpu: suma((p) => p.cpu), ram: suma((p) => p.ram), kbps: null }]
  }
  return (
    <div className="flex h-[calc(100dvh-1.5rem)] flex-col gap-1 overflow-hidden text-xs">
      <Encabezado
        titulo="Consumo y red"
        enVentana={
          <p className="min-w-0 flex-1 truncate text-sm font-semibold">
            {error ? 'Sin respuesta' : !d || d.total.cpu === null ? 'Midiendo…' : `${cpu(d.total.cpu)} · ${mb(d.total.ram)}`}
          </p>
        }
        ayuda={AYUDA}
      />
      <div className={cn('flex min-h-0 flex-1 gap-2', alLado ? 'flex-row gap-4' : 'flex-col')}>
        {d && entran >= 1 && (
          <table className={cn('h-fit tabular-nums', alLado ? 'w-2/5' : 'w-full')}>
            <thead className="sr-only">
              <tr>
                <th>Parte</th>
                <th>CPU</th>
                <th>Memoria</th>
                {conRed && <th>Red</th>}
              </tr>
            </thead>
            <tbody>
              {[...partes, { nombre: 'Toda la PC', detalle: `${mb(d.pc.ram)} de ${mb(d.pc.ram_total)}`, cpu: d.pc.cpu, ram: d.pc.ram, kbps: null }].map((p, i, todas) => (
                <tr key={i} title={p.detalle} style={{ height: RENGLON }} className={cn(i === todas.length - 1 && 'text-muted-foreground')}>
                  <th scope="row" className="w-full max-w-0 truncate p-0 text-left font-normal">
                    {p.nombre}
                  </th>
                  <td className="p-0 pl-2 text-right whitespace-nowrap">{cpu(p.cpu)}</td>
                  <td className="p-0 pl-2 text-right whitespace-nowrap">{mb(p.ram)}</td>
                  {conRed && <td className="p-0 pl-2 text-right whitespace-nowrap">{red(p.kbps)}</td>}
                </tr>
              ))}
            </tbody>
          </table>
        )}
        <div className={cn('grid min-h-0 min-w-0 flex-1 auto-rows-fr gap-2', enDos && 'grid-cols-2 gap-x-4')}>{graficos}</div>
      </div>
    </div>
  )
}

const AYUDA = (
  <>
    <ol className="list-decimal space-y-1.5 pl-5">
      <li>
        <b>CPU</b> es el porcentaje de toda la PC, igual que en el Administrador de tareas: 100 % sería la PC entera.
      </li>
      <li>
        <b>Memoria</b> es la RAM que usa cada parte ahora.
      </li>
      <li>
        <b>Red</b> es lo que entra del estudio y lo que sale a cada plataforma. Tiene que parecerse al bitrate del estudio; si una
        plataforma manda mucho menos, tu conexión no da abasto.
      </li>
      <li>
        Los ffmpeg del núcleo aparecen solo mientras trabajan: las vistas previas con el panel de Delay abierto, la recepción si
        transmitís desde otro programa, y un envío si hay que recomprimirle el video. Lo demás lo manda el núcleo.
      </li>
      <li>
        Los gráficos de red guardan los últimos 30 minutos con stream, en memoria: se borran al reiniciar el núcleo. El de CPU, que
        está en el panel del estudio, muestra los últimos 3 minutos. Ahí, si no se ve el nombre de una línea, pasá el mouse por su valor.
      </li>
    </ol>
    <p>Se actualiza cada 2 segundos. La primera medición de cada parte tarda un momento.</p>
  </>
)

export default function Consumo() {
  const { datos: d, error } = usePoll<Metricas>('/api/metricas', 2000)
  if (location.hash === '#panel') return <Panel d={d} error={!!error} />
  return (
    <>
      <Encabezado
        titulo="Consumo y red"
        acciones={
          <span className="rounded-full bg-muted px-3 py-1 text-sm font-semibold">
            {error ? 'Sin respuesta' : !d || d.total.cpu === null ? 'Midiendo…' : `${cpu(d.total.cpu)} de CPU · ${mb(d.total.ram)}`}
          </span>
        }
        ayuda={AYUDA}
      />
      <div className="space-y-4">
        <Seccion titulo="Partes" descripcion="Lo que usa cada una ahora.">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Parte</TableHead>
                <TableHead className="text-right">CPU</TableHead>
                <TableHead className="text-right">Memoria</TableHead>
                <TableHead className="text-right">Red</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {d?.partes.map((p, i) => (
                <TableRow key={i}>
                  <TableHead scope="row" className="h-auto py-2 font-normal whitespace-normal">
                    <div className="font-medium text-foreground">{p.nombre}</div>
                    <div className="text-xs text-muted-foreground">{p.detalle}</div>
                  </TableHead>
                  <TableCell className="text-right tabular-nums">{cpu(p.cpu)}</TableCell>
                  <TableCell className="text-right tabular-nums">{mb(p.ram)}</TableCell>
                  <TableCell className="text-right tabular-nums">{red(p.kbps)}</TableCell>
                </TableRow>
              ))}
            </TableBody>
            {d && (
              <TableFooter>
                <TableRow>
                  <TableHead scope="row">Todo Rust Live</TableHead>
                  <TableCell className="text-right tabular-nums">{cpu(d.total.cpu)}</TableCell>
                  <TableCell className="text-right tabular-nums">{mb(d.total.ram)}</TableCell>
                  <TableCell />
                </TableRow>
                <TableRow>
                  <TableHead scope="row">Toda la PC</TableHead>
                  <TableCell className="text-right tabular-nums">{cpu(d.pc.cpu)}</TableCell>
                  <TableCell className="text-right tabular-nums">
                    {mb(d.pc.ram)} de {mb(d.pc.ram_total)}
                  </TableCell>
                  <TableCell />
                </TableRow>
              </TableFooter>
            )}
          </Table>
        </Seccion>
        <Red />
      </div>
    </>
  )
}
