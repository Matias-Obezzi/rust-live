// El link para manejar el stream desde el celular. La clave solo se le muestra a esta PC.
import { Seccion } from '@/components/pagina'
import { CopyButton } from '@/components/ui/copy-button'
import { Input } from '@/components/ui/input'
import { useEstado } from '@/lib/estado'

export function Celular() {
  const { estado } = useEstado()
  if (!estado?.phone) return null
  return (
    <Seccion
      titulo="Desde el celular"
      descripcion="Con el celular en el mismo Wi-Fi, abrí este link (mandátelo por WhatsApp, por ejemplo). Lleva una clave: no lo compartas."
    >
      <div className="flex gap-2">
        <Input readOnly value={estado.phone} aria-label="Link para el celular" />
        <CopyButton value={estado.phone} variant="outline">
          Copiar
        </CopyButton>
      </div>
    </Seccion>
  )
}
