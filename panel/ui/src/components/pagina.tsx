// Piezas comunes de las páginas: el título con su ayuda a mano (un botón, no un bloque en cada pantalla) y las secciones.
import { CircleHelpIcon } from 'lucide-react'
import * as React from 'react'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Dialog, DialogBody, DialogContent, DialogHeader, DialogTitle, DialogTrigger } from '@/components/ui/dialog'
import { ventana } from '@/lib/api'
import { cn } from '@/lib/utils'

/**
 * Título de la página, acciones a la derecha y un botón "Cómo se usa" que abre el tutorial de la pantalla.
 * Adentro de Rust Live el título ya está a la vista y la ayuda la abre el signo de la ventana (evento `ayuda`). Donde no hay
 * ese signo, `enVentana` es lo que ocupa el lugar del título y el botón cierra la fila.
 */
export function Encabezado({
  titulo,
  acciones,
  ayuda,
  enVentana,
}: {
  titulo: React.ReactNode
  acciones?: React.ReactNode
  ayuda?: React.ReactNode
  enVentana?: React.ReactNode
}) {
  const [abierta, setAbierta] = React.useState(false)
  React.useEffect(() => {
    const abrir = () => setAbierta(true)
    window.addEventListener('ayuda', abrir)
    return () => window.removeEventListener('ayuda', abrir)
  }, [])
  const signoAfuera = !!ventana && enVentana === undefined
  return (
    <header className={cn('flex flex-wrap items-center', ventana ? 'gap-1' : 'mb-5 gap-3', signoAfuera && acciones && 'mb-3', ventana && enVentana && 'items-start')}>
      <h1 className={cn('text-xl font-bold tracking-tight md:text-2xl', ventana && 'sr-only')}>{titulo}</h1>
      {ventana && enVentana}
      {ayuda && (
        <Dialog open={abierta} onOpenChange={setAbierta}>
          {!signoAfuera && (
            <DialogTrigger asChild>
              <Button variant="ghost" size="icon" className={cn('size-8 text-muted-foreground', ventana && 'order-last')} aria-label="Cómo se usa" title="Cómo se usa">
                <CircleHelpIcon />
              </Button>
            </DialogTrigger>
          )}
          <DialogContent className="sm:max-w-xl">
            <DialogHeader>
              <DialogTitle>Cómo se usa: {titulo}</DialogTitle>
            </DialogHeader>
            <DialogBody className="space-y-2 text-sm text-muted-foreground [&_b]:text-foreground [&_strong]:text-foreground">{ayuda}</DialogBody>
          </DialogContent>
        </Dialog>
      )}
      <div className="ml-auto flex flex-wrap items-center gap-2">{acciones}</div>
    </header>
  )
}

/** Una tarjeta con título: la unidad de cada página. */
export function Seccion({
  titulo,
  descripcion,
  acciones,
  className,
  children,
}: {
  titulo?: React.ReactNode
  descripcion?: React.ReactNode
  acciones?: React.ReactNode
  className?: string
  children: React.ReactNode
}) {
  return (
    <Card className={cn('gap-3 py-4 shadow-none', className)}>
      {(titulo || acciones) && (
        <CardHeader className="flex flex-wrap items-start gap-2 px-4">
          <div className="mr-auto space-y-1">
            {titulo && <CardTitle className="text-sm font-semibold tracking-wide uppercase">{titulo}</CardTitle>}
            {descripcion && <CardDescription>{descripcion}</CardDescription>}
          </div>
          {acciones}
        </CardHeader>
      )}
      <CardContent className="px-4">{children}</CardContent>
    </Card>
  )
}

/**
 * Guarda solo, un momento después del último cambio. `valor` es lo que hay que guardar (en texto, para comparar) o `null`
 * si todavía no se puede: mientras tanto espera. Al irse de la página guarda lo que quedó sin guardar.
 */
export function useGuardarSolo(valor: string | null, guardar: (valor: string) => void, espera = 800) {
  const ultimo = React.useRef(guardar)
  ultimo.current = guardar
  const pendiente = React.useRef<string | null>(null)
  React.useEffect(() => {
    pendiente.current = valor
    if (valor === null) return
    const t = setTimeout(() => {
      pendiente.current = null
      ultimo.current(valor)
    }, espera)
    return () => clearTimeout(t)
  }, [valor, espera])
  React.useEffect(() => {
    const ya = () => {
      if (pendiente.current !== null) ultimo.current(pendiente.current)
      pendiente.current = null
    }
    window.addEventListener('pagehide', ya)
    return () => {
      window.removeEventListener('pagehide', ya)
      ya()
    }
  }, [])
}

/** La barra de guardar: siempre abajo a la vista, con el botón a la izquierda y lo que pasó al lado. */
export function BarraGuardar({
  guardar,
  msg,
  guardando,
  disabled,
}: {
  guardar: () => void
  msg: { texto: string; error?: boolean }
  guardando?: boolean
  disabled?: boolean
}) {
  return (
    <div
      className={cn(
        'sticky z-(--z-raised) flex flex-wrap items-center gap-3 rounded-xl border bg-card p-3 shadow-sm [@media(max-height:600px)]:static',
        ventana ? 'bottom-2' : 'bottom-[calc(3.5rem+env(safe-area-inset-bottom)+0.5rem)] md:bottom-4',
      )}
    >
      <Button disabled={disabled} loading={guardando} onClick={guardar} className="max-sm:w-full">
        Guardar
      </Button>
      <p aria-live="polite" className={cn('min-w-48 flex-1 text-sm', msg.error ? 'text-destructive' : 'text-muted-foreground')}>
        {msg.texto}
      </p>
    </div>
  )
}

/** Columnas que se apilan en angosto: una sola en el panel de OBS, dos o más en pantalla grande. */
export function Columnas({ className, children }: { className?: string; children: React.ReactNode }) {
  return <div className={cn('grid gap-4 *:min-w-0 lg:grid-cols-2', className)}>{children}</div>
}
