// Configuración, en pestañas con su propia ayuda: Plataformas (apps, cuentas y la clave de transmisión de cada una),
// Prioridades (bitrate, plataforma principal y prueba de subida) y Stream Deck.
import { ChevronRightIcon } from 'lucide-react'
import * as React from 'react'
import { Celular } from '@/components/celular'
import { Columnas, Encabezado, Seccion } from '@/components/pagina'
import { Confirmer, confirm } from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Spinner } from '@/components/ui/spinner'
import { Switch } from '@/components/ui/switch'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { toast } from '@/components/ui/toast'
import { abrirAfuera, cargarScript, esLocal, get, post, ventana } from '@/lib/api'
import { type Destino, useEstado } from '@/lib/estado'
import { hace, numero } from '@/lib/formato'
import { cn } from '@/lib/utils'
import { Prioridades } from './prioridades'

// globales de /plataformas.js (un script clásico): se leen recién después de cargarlo
interface Plataforma {
  nombre: string
  servidor: string
  pasos: string
  es: (d: Destino) => boolean
}
declare const PLATAFORMAS: Record<string, Plataforma>
declare function plataformaDe(d: Destino): string

interface Cuenta {
  cuenta?: string
  estado?: string
  mensaje?: string
  conectada?: boolean
  como?: string
  codigo?: string
  link?: string
}
interface ConfigResp {
  config: Record<string, string>
  kick_secreto: boolean
  cuentas: Record<string, Cuenta>
}
const CAMPOS = ['client_id', 'kick_client_id'] // los nombres de las cuentas salen de cada conexión
const CUENTAS: Record<string, [string, string, string]> = {
  canal_twitch: ['twitch', 'Tu cuenta', 'para cambiar título y categoría'],
  bot_twitch: ['twitch', 'El bot', 'para hablar, moderar y clipear'],
  canal_kick: ['kick', 'Tu cuenta', 'para cambiar título y categoría'],
  bot_kick: ['kick', 'El bot', 'para hablar y moderar'],
}

type Tono = 'on' | 'err' | 'medio' | ''
const color: Record<Tono, string> = {
  on: 'bg-exito',
  err: 'bg-destructive',
  medio: 'bg-aviso',
  '': 'bg-muted-foreground/50',
}

function Punto({ tono, children, className }: { tono: Tono; children?: React.ReactNode; className?: string }) {
  return (
    <span className={cn('inline-flex min-w-0 items-center gap-1.5 text-sm text-muted-foreground', className)}>
      <span aria-hidden className={cn('size-2 shrink-0 rounded-full', color[tono])} />
      {children}
    </span>
  )
}

type Msg = { texto: string; error?: boolean }
function Estado({ msg }: { msg: Msg }) {
  return (
    <p role="status" className={cn('min-h-5 text-sm', msg.error ? 'text-destructive' : 'text-muted-foreground')}>
      {msg.texto}
    </p>
  )
}

function Campo({ id, label, className, children }: { id: string; label: React.ReactNode; className?: string; children: React.ReactNode }) {
  return (
    <div className={cn('grid min-w-0 gap-1.5', className)}>
      <Label htmlFor={id}>{label}</Label>
      {children}
    </div>
  )
}

const hint = 'text-sm text-muted-foreground'
const enlace = 'text-foreground underline underline-offset-2'

function Pasos({ titulo, children }: { titulo: string; children: React.ReactNode }) {
  return (
    <Collapsible className="mt-4 rounded-lg border text-sm">
      <CollapsibleTrigger className="group flex w-full items-center gap-2 px-3 py-2 font-medium outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50">
        <ChevronRightIcon aria-hidden className="size-4 transition-transform group-data-[state=open]:rotate-90" />
        {titulo}
      </CollapsibleTrigger>
      <CollapsibleContent className="px-3 pb-3 text-muted-foreground [&_b]:text-foreground [&_code]:text-foreground">
        <ol className="list-decimal space-y-1 pl-5">{children}</ol>
      </CollapsibleContent>
    </Collapsible>
  )
}

function SeccionBotonera() {
  const [lista, setLista] = React.useState<{ nombre: string; instalado: boolean }[]>()
  const [msg, setMsg] = React.useState<Msg>({ texto: '' })
  const [ocupado, setOcupado] = React.useState(false)
  const revisar = () => get<{ nombre: string; instalado: boolean }[]>('/api/botonera').then(setLista, () => {})
  React.useEffect(() => {
    revisar()
  }, [])

  async function instalar() {
    setOcupado(true)
    setMsg({ texto: 'Instalando…' })
    try {
      const d = await post<{ nombre: string; reiniciada?: boolean }[]>('/api/botonera/instalar', {})
      setMsg({
        texto: !d.length
          ? 'No encontré Stream Deck ni StreamDock en esta PC.'
          : 'Listo: ' +
            d.map((a) => `${a.nombre} ${a.reiniciada ? '(lo reinicié)' : '(abrilo para que lo cargue)'}`).join(', ') +
            '. Buscá la categoría Rust Live y arrastrá los botones que quieras.',
      })
    } catch (err) {
      setMsg({ texto: (err as Error).message, error: true })
    }
    setOcupado(false)
    revisar()
  }

  const todas = !!lista?.length && lista.every((a) => a.instalado)
  const estado = !lista ? (
    <Punto tono="">Revisando…</Punto>
  ) : (
    <Punto tono={!lista.length ? 'err' : todas ? 'on' : 'medio'}>
      {!lista.length
        ? 'No encontré Stream Deck ni StreamDock'
        : lista.map((a) => `${a.nombre}: ${a.instalado ? 'instalada' : 'sin instalar'}`).join(' · ')}
    </Punto>
  )

  return (
    <Seccion titulo="Botonera" acciones={estado}>
      <div className="grid gap-3">
        <p className={hint}>
          Botones para tu Stream Deck (Elgato) o StreamDock (Mirabox) que manejan todo Rust Live y muestran en la tecla cómo está cada cosa.
        </p>
        <div>
          <Button disabled={!lista?.length || ocupado} onClick={instalar}>
            {todas ? 'Actualizar los botones' : 'Instalar los botones'}
          </Button>
        </div>
        <p className={hint}>
          Se instala en las que encuentre en esta PC y se reinicia su programa para que lo cargue. Después, en la botonera, buscá la categoría{' '}
          <b className="text-foreground">Rust Live</b> y arrastrá los que quieras. Si actualizaste Rust Live, tocá el botón de arriba para tener los
          nuevos.
        </p>
        <ul className={cn(hint, 'grid list-disc gap-x-8 gap-y-1 pl-5 sm:grid-cols-2 [&_b]:text-foreground')}>
          <li><b>En vivo</b>: transmitir, delay, plataformas, título y categoría</li>
          <li><b>Grabar</b>: grabar, pausar, captura, guardar los últimos segundos</li>
          <li><b>Escenas</b>: ir a una escena, mostrar u ocultar, modo estudio, pasar al aire</li>
          <li><b>Audio</b>: silenciar, subir o bajar el volumen de una fuente</li>
          <li><b>Lo demás</b>: reiniciar una fuente o el bot, vista previa, deshacer, rehacer</li>
        </ul>
        <Estado msg={msg} />
      </div>
    </Seccion>
  )
}

function Cuentas({ plataforma, datos, conectar }: { plataforma: string; datos?: ConfigResp; conectar: (tipo: string) => void }) {
  return (
    <Seccion
      titulo="Cuentas conectadas"
      descripcion="Entrá con cada cuenta al conectarla: de ahí salen tu canal y el nombre del bot. El bot puede ser tu misma cuenta o una aparte."
    >
      <ul className="divide-y">
        {datos &&
          Object.entries(CUENTAS)
            .filter(([, [p]]) => p === plataforma)
            .map(([tipo, [, nombre, para]]) => {
              const c = datos.cuentas[tipo] ?? {}
              const esperando = c.estado === 'esperando'
              const app = !!datos.config[plataforma === 'twitch' ? 'client_id' : 'kick_client_id']
              return (
                <li key={tipo} className="flex flex-wrap items-center gap-x-3 gap-y-2 py-3 first:pt-0 last:pb-0">
                  <div className="min-w-0 flex-1 basis-48">
                    <div className="font-medium break-words">{nombre + (c.conectada && c.cuenta ? ` (${c.cuenta})` : '')}</div>
                    <div className={cn('text-sm break-words', c.estado === 'error' ? 'text-destructive' : 'text-muted-foreground')}>
                      {esperando || c.estado === 'error'
                        ? c.mensaje
                        : c.conectada
                          ? `Conectada${c.como ? ' como ' + c.como : ''}, ${para}`
                          : app
                            ? `Sin conectar, ${para}`
                            : 'Primero pegá el Client ID de tu app'}
                    </div>
                    {esperando && c.codigo && (
                      <div className="text-sm">
                        Código: <b className="font-mono">{c.codigo}</b> ·{' '}
                        <a className={enlace} href={c.link} target="_blank" rel="noopener">
                          abrir Twitch
                        </a>
                      </div>
                    )}
                  </div>
                  <Punto tono={esperando ? 'medio' : c.conectada ? 'on' : 'err'}>
                    {esperando ? 'Esperando' : c.conectada ? 'Conectada' : 'Falta'}
                  </Punto>
                  <Button variant={c.conectada ? 'outline' : 'default'} disabled={esperando || !app} onClick={() => conectar(tipo)}>
                    {c.conectada ? 'Conectar de nuevo' : 'Conectar'}
                  </Button>
                </li>
              )
            })}
      </ul>
    </Seccion>
  )
}

// --- transmisión: la clave de cada plataforma es un destino del delay ---
function FilaDestino({ d, sinVertical, refrescar }: { d: Destino; sinVertical: boolean; refrescar: () => void }) {
  const [abierto, setAbierto] = React.useState(false)
  const [url, setUrl] = React.useState(d.url)
  const [clave, setClave] = React.useState('')
  const [error, setError] = React.useState('')
  const [tono, texto]: [Tono, string] = !d.enabled
    ? ['', 'Pausada']
    : d.state === 'live'
      ? ['on', 'Transmitiendo']
      : d.state === 'error'
        ? ['err', 'Error: ' + d.error]
        : sinVertical
          ? ['medio', 'Falta prender el lienzo vertical en Ajustes → Transmisión']
          : ['', 'Lista: transmite cuando el estudio mande']

  const salto = !!d.ultimo_descarte && Date.now() / 1000 - d.ultimo_descarte < 120
  const atrasada = d.state === 'live' && (salto || (d.atraso ?? 0) >= 2)

  const fallo = (e: Error) => toast.error(e.message)

  async function quitar() {
    if (
      !(await confirm({
        title: `¿Quitar ${d.name}?`,
        description: 'Deja de transmitir ahí y se borra su clave.',
        confirmText: 'Quitar',
        variant: 'destructive',
      }))
    )
      return
    post('/api/destinations/delete', { id: d.id }).then(refrescar, fallo)
  }

  async function guardar() {
    try {
      await post('/api/destinations/update', { id: d.id, url, key: clave })
    } catch (e) {
      return setError((e as Error).message)
    }
    setAbierto(false)
    setClave('')
    setError('')
    refrescar()
  }

  return (
    <li className="grid gap-3 py-3 first:pt-0 last:pb-0">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <span aria-hidden className={cn('size-2 shrink-0 rounded-full', color[tono])} />
        <div className="min-w-0 flex-1 basis-40">
          <div className="font-medium break-words">{d.name}</div>
          <div className={cn('text-sm break-all', tono === 'err' ? 'text-destructive' : 'text-muted-foreground')}>{`${texto} · ${d.url}`}</div>
        </div>
        <Label className="cursor-pointer">
          <Switch
            checked={d.enabled}
            aria-label={`Transmitir a ${d.name}`}
            onCheckedChange={(v) => post('/api/destinations/enable', { id: d.id, enabled: v }).then(refrescar, fallo)}
          />
          Activa
        </Label>
        <Label className="cursor-pointer" title="Recibe el lienzo vertical en vez del horizontal">
          <Switch
            checked={!!d.vertical}
            aria-label={`Mandar el lienzo vertical a ${d.name}`}
            onCheckedChange={(v) => post('/api/destinations/update', { id: d.id, vertical: v }).then(refrescar, fallo)}
          />
          Vertical
        </Label>
        <div className="flex flex-wrap gap-2">
          <Button
            variant="outline"
            size="sm"
            aria-label={`Cambiar la clave de ${d.name}`}
            onClick={() => {
              setUrl(d.url)
              setAbierto(true)
            }}
          >
            Cambiar clave
          </Button>
          <Button variant="destructive" size="sm" aria-label={`Quitar ${d.name}`} onClick={quitar}>
            Quitar
          </Button>
        </div>
      </div>
      {atrasada && (
        <p className={cn('rounded-md px-2 py-1.5 text-xs', salto ? 'bg-destructive/10 text-destructive' : 'bg-aviso/10 text-aviso')}>
          {salto ? `Saltó ${hace(d.ultimo_descarte!)}` : `${numero(d.atraso ?? 0, 1)} s atrasada`}: la subida no da abasto. Bajale el bitrate a esta
          plataforma o al estudio.
        </p>
      )}
      {abierto && (
        <div className="grid gap-2 rounded-lg border p-3">
          <div className="grid gap-3 sm:grid-cols-2">
            <Campo id={`url-${d.id}`} label="URL del servidor">
              <Input id={`url-${d.id}`} autoComplete="off" spellCheck={false} value={url} onChange={(e) => setUrl(e.target.value)} />
            </Campo>
            <Campo id={`clave-${d.id}`} label="Clave nueva">
              <Input
                id={`clave-${d.id}`}
                type="password"
                autoComplete="off"
                placeholder="Vacía: queda la que está"
                autoFocus
                value={clave}
                onChange={(e) => setClave(e.target.value)}
              />
            </Campo>
          </div>
          <div className="flex flex-wrap gap-2">
            <Button onClick={guardar}>Guardar</Button>
            <Button
              variant="ghost"
              onClick={() => {
                setAbierto(false)
                setClave('')
                setError('')
              }}
            >
              Cancelar
            </Button>
          </div>
          <Estado msg={{ texto: error, error: true }} />
        </div>
      )}
    </li>
  )
}

function Agregar({ tab, p, otra, refrescar }: { tab: string; p: Plataforma; otra: boolean; refrescar: () => void }) {
  const otras = tab === 'otras'
  const [nombre, setNombre] = React.useState('')
  const [url, setUrl] = React.useState(p.servidor)
  const [clave, setClave] = React.useState('')
  const [vertical, setVertical] = React.useState(false)
  const [error, setError] = React.useState('')

  async function agregar() {
    try {
      await post('/api/destinations/add', {
        name: otras ? nombre : p.nombre,
        url,
        key: clave,
        vertical,
      })
    } catch (e) {
      return setError((e as Error).message)
    }
    refrescar()
  }

  return (
    <div className="grid gap-3">
      <p className={hint}>
        {otra
          ? 'Otra clave es otra transmisión a la vez: sirve para mandar el lienzo vertical aparte.'
          : `Todavía no hay clave: sin ella no se transmite a ${p.nombre}.`}
      </p>
      <div className={cn('grid gap-3', otras ? 'sm:grid-cols-3' : 'sm:grid-cols-2')}>
        {otras && (
          <Campo id={`nombre-${tab}`} label="Nombre">
            <Input id={`nombre-${tab}`} maxLength={40} autoComplete="off" value={nombre} onChange={(e) => setNombre(e.target.value)} />
          </Campo>
        )}
        <Campo id={`url-${tab}`} label="URL del servidor">
          <Input
            id={`url-${tab}`}
            autoComplete="off"
            spellCheck={false}
            placeholder="rtmp://..."
            value={url}
            onChange={(e) => setUrl(e.target.value)}
          />
        </Campo>
        <Campo id={`clave-${tab}`} label="Clave de transmisión">
          <Input id={`clave-${tab}`} type="password" autoComplete="off" value={clave} onChange={(e) => setClave(e.target.value)} />
        </Campo>
      </div>
      <div className="flex flex-wrap items-center gap-4">
        <Button onClick={agregar}>Agregar</Button>
        <Label className="cursor-pointer">
          <Switch checked={vertical} onCheckedChange={setVertical} />
          Recibe el lienzo vertical
        </Label>
      </div>
      <Estado msg={{ texto: error, error: true }} />
    </div>
  )
}

function Transmision({ tab }: { tab: string }) {
  const { estado, refrescar } = useEstado()
  const [otra, setOtra] = React.useState(false)
  const otras = tab === 'otras'
  const p: Plataforma = otras ? { nombre: 'otra plataforma', servidor: '', pasos: '', es: () => false } : PLATAFORMAS[tab]
  const suyos = (estado?.destinations ?? []).filter((d) => plataformaDe(d) === tab)
  return (
    <Seccion titulo="Transmisión">
      <div className="grid gap-3">
        {suyos.length > 0 && (
          <ul className="divide-y">
            {suyos.map((d) => (
              <FilaDestino key={d.id} d={d} sinVertical={!!d.vertical && !estado?.vertical_port} refrescar={refrescar} />
            ))}
          </ul>
        )}
        {estado && (!suyos.length || otra) && (
          <Agregar
            key={suyos.length}
            tab={tab}
            p={p}
            otra={suyos.length > 0}
            refrescar={() => {
              setOtra(false)
              refrescar()
            }}
          />
        )}
        {suyos.length > 0 && !otra && (
          <div>
            <Button variant="outline" size="sm" onClick={() => setOtra(true)}>
              Agregar otra clave
            </Button>
          </div>
        )}
        {/* los pasos vienen escritos en HTML en /plataformas.js, nuestro */}
        {p.pasos && (
          <p className={cn(hint, '[&_a]:text-foreground [&_a]:underline [&_b]:text-foreground')} dangerouslySetInnerHTML={{ __html: p.pasos }} />
        )}
      </div>
    </Seccion>
  )
}

const SECCIONES: Record<string, string> = {
  plataformas: 'Plataformas',
  prioridades: 'Bitrate',
  botonera: 'Stream Deck y celular',
}

const AYUDA: Record<string, React.ReactNode> = {
  plataformas: (
    <>
      <ol className="list-decimal space-y-1 pl-5 [&_code]:text-foreground">
        <li>Cada plataforma tiene su pestaña. Usá solo las que te sirvan y dejá las otras vacías.</li>
        <li>
          En Twitch y en Kick: creá una app (la pestaña dice cómo, son gratis) y pegá sus claves: se guardan solas. Después conectá las cuentas con
          los botones: tu canal y el nombre del bot salen de la cuenta con la que entrás en cada una.
        </li>
        <li>
          En <b>Transmisión</b> de cada pestaña va tu clave de transmisión: al transmitir, el stream sale a cada plataforma que tenga
          clave. El interruptor <b>Activa</b> la pausa sin cortar las demás.
        </li>
        <li>
          <b>Vertical</b> le manda a esa plataforma el lienzo vertical en vez del horizontal (TikTok, Shorts, Instagram). Se prende en Ajustes →
          Transmisión y se acomoda en Estudio. Para mandar los dos a la misma, agregá otra clave.
        </li>
        <li>
          Si el bot usa una cuenta aparte, hacelo moderador en tu chat: <code>/mod</code> y el nombre del bot. Su cuenta se conecta con la sesión de
          esa cuenta: conviene abrir el link en una ventana de incógnito.
        </li>
      </ol>
      <p>
        <b>¿Qué cuenta uso para el bot?</b> Podés poner tu propia cuenta, y el bot hace de mod y de bot con tu nombre: como sos el dueño del canal, no
        hace falta darle moderador. O podés crear una cuenta nueva y usarla de bot: así sus mensajes se distinguen de los tuyos en el chat. Cualquiera
        de las dos anda igual.
      </p>
      <p>Todo queda guardado en esta PC; las claves no se suben a ningún lado.</p>
    </>
  ),
  prioridades: (
    <>
      <ol className="list-decimal space-y-1 pl-5">
        <li>
          <b>Bitrate de cada plataforma</b>: igual que el estudio, o uno propio. Con uno propio y NVIDIA, el estudio codifica también esa
          calidad y se puede cambiar en vivo sin cortes: tarda unos 3 s, más el delay. Sin NVIDIA, o si transmitís desde otro programa, el video se
          recomprime y cambiarlo reconecta a esa plataforma unos segundos. Más que el estudio no se puede: queda igual que el estudio.
        </li>
        <li>
          <b>Plataforma principal</b>: la que tiene que andar siempre bien. Si se atrasa o salta, las demás bajan al <b>piso</b> de un salto; cuando
          la principal anda bien 3 minutos, vuelven a lo suyo, también de un salto. Sin NVIDIA cada cambio corta a esa plataforma unos segundos. Si subir la hizo
          andar mal, la próxima vez espera el doble. Si con las demás en el piso la principal sigue mal, el problema es su conexión: las demás vuelven
          a lo suyo y no se insiste hasta que la principal se arregle; salvo que otra también se atrase: eso es la subida, que no da para todas, y las
          demás quedan en el piso. Al terminar el stream todas vuelven a lo configurado.
        </li>
        <li>
          <b>Prueba de subida</b>: sin stream, mide cuánto pasa por una conexión hasta Twitch y te dice qué bitrate usar en el estudio.
        </li>
      </ol>
      <p>Si la principal se sigue atrasando con las demás en el piso, el límite es la conexión hasta esa plataforma: bajale el bitrate al estudio.</p>
    </>
  ),
  botonera: (
    <ol className="list-decimal space-y-1 pl-5">
      <li>
        Funciona con Stream Deck (Elgato) y StreamDock (Mirabox). Tocá <b>Instalar los botones</b> con el programa de la botonera instalado.
      </li>
      <li>
        En la botonera, buscá la categoría <b>Rust Live</b> y arrastrá un botón a una tecla. En los de escena, fuente, volumen, plataforma y título,
        elegí abajo cuál maneja.
      </li>
      <li>
        El color dice cómo está: <b>rojo</b>, al aire, grabando o silenciado; <b>verde</b>, prendido; <b>gris</b>, apagado. El de delay es rojo sin
        delay y verde con los segundos.
      </li>
    </ol>
  ),
}

export default function Pagina() {
  const [listo, setListo] = React.useState<boolean | 'error'>(false)
  // el # elige la pestaña: #prioridades, #botonera o una plataforma (#kick, #youtube...)
  const inicial = location.hash.slice(1)
  const [seccion, setSeccion] = React.useState(() => (inicial in SECCIONES ? inicial : 'plataformas'))
  const [pestana, setPestana] = React.useState(() => (inicial in SECCIONES ? '' : inicial) || 'twitch')
  // la ventana cambia de sección tocando solo el #, sin recargar
  React.useEffect(() => {
    const ir = () => {
      const h = location.hash.slice(1)
      setSeccion(h in SECCIONES ? h : 'plataformas')
      if (!(h in SECCIONES)) setPestana(h || 'twitch')
    }
    addEventListener('hashchange', ir)
    return () => removeEventListener('hashchange', ir)
  }, [])
  const [datos, setDatos] = React.useState<ConfigResp>()
  const [campos, setCampos] = React.useState<Record<string, string>>({})
  const [secreto, setSecreto] = React.useState('')
  const [secretoGuardado, setSecretoGuardado] = React.useState(false)
  const [msg, setMsg] = React.useState<Msg>({ texto: '' })

  const avisar = (texto: string, error = false) => setMsg({ texto, error })

  const leer = React.useCallback(async (llenar = false) => {
    let d: ConfigResp
    try {
      d = await get<ConfigResp>('/api/config')
    } catch (e) {
      return avisar((e as Error).message, true)
    }
    if (llenar) {
      setCampos(Object.fromEntries(CAMPOS.map((c) => [c, d.config[c] || ''])))
      setSecretoGuardado(d.kick_secreto)
    }
    setDatos(d)
  }, [])

  React.useEffect(() => {
    leer(true)
    cargarScript('/plataformas.js').then(
      () => setListo(true),
      () => setListo('error'),
    )
  }, [leer])

  // mientras una cuenta espera que la conectes en el navegador, se relee cada 2 s
  React.useEffect(() => {
    if (!datos || !Object.values(datos.cuentas).some((c) => c.estado === 'esperando')) return
    const t = setTimeout(() => leer(), 2000)
    return () => clearTimeout(t)
  }, [datos, leer])

  async function conectar(tipo: string) {
    // desde la PC, el login va al navegador de siempre (no a la ventana de la app). Desde otro lado, la pestaña se abre
    // ya, con el click: si se abre después de esperar al servidor, el navegador la bloquea
    const ventana = esLocal ? null : window.open('', '_blank')
    let d: { link: string }
    try {
      d = await post<{ link: string }>('/api/config/conectar', { tipo })
    } catch (e) {
      ventana?.close()
      return avisar((e as Error).message, true)
    }
    if (ventana) ventana.location = d.link
    else abrirAfuera(d.link)
    leer()
  }

  // al salir de un campo, si cambió: a medio pegar no sirve, y cada guardado reinicia el bot
  async function guardar() {
    if (!datos || (!secreto && CAMPOS.every((c) => (campos[c] ?? '').trim() === (datos.config[c] || '')))) return
    // con otra app, las cuentas conectadas dejan de servir y se borran: que no pase por tocar una letra sin querer
    const pierde = Object.entries(CUENTAS).some(([tipo, [p]]) => {
      const c = p === 'twitch' ? 'client_id' : 'kick_client_id'
      return datos.cuentas[tipo]?.conectada && (campos[c] ?? '').trim() !== (datos.config[c] || '')
    })
    if (
      pierde &&
      !(await confirm({
        title: '¿Cambiar el Client ID?',
        description: 'Las cuentas conectadas con la app de antes se desconectan y hay que conectarlas de nuevo.',
        confirmText: 'Cambiar',
        variant: 'destructive',
      }))
    )
      return setCampos(Object.fromEntries(CAMPOS.map((c) => [c, datos.config[c] || ''])))
    avisar('Guardando…')
    try {
      await post('/api/config/guardar', {
        ...Object.fromEntries(CAMPOS.map((c) => [c, campos[c] ?? ''])),
        kick_client_secret: secreto,
      })
    } catch (e) {
      return avisar((e as Error).message, true)
    }
    setSecreto('')
    avisar('Guardado. El bot se reinicia solo; el stream no se toca.')
    leer(true)
  }
  const alSalir = {
    onBlur: guardar,
    onKeyDown: (e: React.KeyboardEvent<HTMLInputElement>) => e.key === 'Enter' && e.currentTarget.blur(),
  }
  const guardado = <Estado msg={msg.texto ? msg : { texto: 'Se guarda solo al salir del campo.' }} />

  const campo = (c: string) => ({
    id: c,
    autoComplete: 'off',
    spellCheck: false,
    value: campos[c] ?? '',
    ...alSalir,
    onChange: (e: React.ChangeEvent<HTMLInputElement>) => setCampos((v) => ({ ...v, [c]: e.target.value })),
  })

  // las que solo reciben el stream (YouTube, Facebook...): una pestaña cada una, armada desde plataformas.js
  const solo = listo === true ? [...Object.keys(PLATAFORMAS).filter((p) => p !== 'twitch' && p !== 'kick'), 'otras'] : []
  const tabs = ['twitch', 'kick', ...solo]
  const tab = tabs.includes(pestana) ? pestana : 'twitch'
  const elegir = (p: string) => {
    setPestana(p)
    history.replaceState(null, '', '#' + p)
  }
  const elegirSeccion = (v: string) => {
    setSeccion(v)
    history.replaceState(null, '', '#' + (v === 'plataformas' ? tab : v))
  }

  return (
    <>
      <Confirmer />
      <Encabezado titulo={ventana ? SECCIONES[seccion] : 'Configuración'} ayuda={AYUDA[seccion]} />

      <Tabs value={seccion} onValueChange={elegirSeccion}>
        <TabsList aria-label="Sección" className={cn('mb-2', ventana && 'hidden')}>
          {Object.entries(SECCIONES).map(([v, nombre]) => (
            <TabsTrigger key={v} value={v} className="px-3">
              {nombre}
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent value="prioridades">
          <Prioridades />
        </TabsContent>
        <TabsContent value="botonera" className={cn('grid gap-4', !ventana && 'max-w-3xl')}>
          <SeccionBotonera />
          <Celular />
        </TabsContent>
        <TabsContent value="plataformas" className="grid gap-4">
          {listo === 'error' ? (
            <p className="text-sm text-destructive" role="status">
              No cargó la lista de plataformas. Volvé a abrir la página.
            </p>
          ) : !listo ? (
            <Spinner className="mx-auto" />
          ) : (
            <Tabs value={tab} onValueChange={elegir}>
              <TabsList aria-label="Plataforma" className="h-auto w-full flex-wrap">
                {tabs.map((t) => (
                  <TabsTrigger key={t} value={t} className="min-w-20">
                    {t === 'otras' ? 'Otras' : PLATAFORMAS[t].nombre}
                  </TabsTrigger>
                ))}
              </TabsList>

              <TabsContent value="twitch">
                <Columnas>
                  <Seccion titulo="App y cuentas">
                    <Campo id="client_id" label="Client ID de tu app">
                      <Input {...campo('client_id')} />
                    </Campo>
                    {guardado}
                    <Pasos titulo="Cómo crear la app de Twitch">
                      <li>
                        Entrá a{' '}
                        <a className={enlace} href="https://dev.twitch.tv/console/apps" target="_blank" rel="noopener">
                          dev.twitch.tv/console/apps
                        </a>{' '}
                        con tu cuenta. Twitch pide tener activada la verificación en dos pasos.
                      </li>
                      <li>
                        Tocá <b>Registrar tu aplicación</b>. Nombre: el que quieras. URL de redireccionamiento OAuth: <code>http://localhost</code>.
                        Categoría: <b>Chat Bot</b>. Tipo de cliente: <b>Público</b>.
                      </li>
                      <li>
                        Creala, entrá a <b>Administrar</b> y copiá el <b>ID de cliente</b> acá arriba.
                      </li>
                    </Pasos>
                  </Seccion>
                  <div className="grid min-w-0 content-start gap-4">
                    <Cuentas plataforma="twitch" datos={datos} conectar={conectar} />
                    <Transmision tab="twitch" />
                  </div>
                </Columnas>
              </TabsContent>

              <TabsContent value="kick">
                <Columnas>
                  <Seccion titulo="App y cuentas">
                    <div className="grid gap-3">
                      <div className="grid gap-3 sm:grid-cols-2">
                        <Campo id="kick_client_id" label="Client ID de tu app">
                          <Input {...campo('kick_client_id')} />
                        </Campo>
                        <Campo id="kick_client_secret" label="Clave secreta (Client Secret)">
                          <Input
                            id="kick_client_secret"
                            type="password"
                            autoComplete="off"
                            placeholder={secretoGuardado ? 'Guardada. Pegá otra para cambiarla' : ''}
                            value={secreto}
                            {...alSalir}
                            onChange={(e) => setSecreto(e.target.value)}
                          />
                        </Campo>
                      </div>
                      {guardado}
                    </div>
                    <Pasos titulo="Cómo crear la app de Kick">
                      <li>
                        En{' '}
                        <a className={enlace} href="https://kick.com/settings/developer" target="_blank" rel="noopener">
                          kick.com/settings/developer
                        </a>
                        , con tu cuenta, tocá <b>Crear app</b>. Kick pide tener activada la verificación en dos pasos.
                      </li>
                      <li>
                        Nombre: el que quieras. URL de redirección: <code>http://localhost:47614/callback</code>.
                      </li>
                      <li>
                        Activá estos permisos: leer la información del usuario, escribir en el chat, moderación (banear), moderación de mensajes del
                        chat, leer la información del canal y escribir la información del canal.
                      </li>
                      <li>
                        Copiá el <b>Client ID</b> y la <b>Client Secret</b> acá arriba. La clave secreta no se vuelve a mostrar: para cambiarla, pegá
                        la nueva.
                      </li>
                    </Pasos>
                  </Seccion>
                  <div className="grid min-w-0 content-start gap-4">
                    <Cuentas plataforma="kick" datos={datos} conectar={conectar} />
                    <Transmision tab="kick" />
                  </div>
                </Columnas>
              </TabsContent>

              {solo.map((t) => (
                <TabsContent key={t} value={t} className={cn('grid gap-4', !ventana && 'max-w-3xl')}>
                  <Transmision tab={t} />
                  <p className={hint}>
                    {t === 'otras'
                      ? 'Cualquier otra plataforma o servidor que acepte RTMP: ponele un nombre, la URL y la clave.'
                      : `En ${PLATAFORMAS[t].nombre} se transmite con el mismo delay que en las demás. El bot, el chat y el título todavía son solo de Twitch y Kick.`}
                  </p>
                </TabsContent>
              ))}
            </Tabs>
          )}
        </TabsContent>
      </Tabs>
    </>
  )
}
