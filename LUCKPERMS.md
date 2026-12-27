# Permisos de LuckPerms — CornetaJBL v2.5.0

Todos los comandos usan ahora una **única sintaxis** bajo `/corneta`.

## 1. Lista de nodos para agregar en la página de LuckPerms (`/lp editor`)

| Nodo de permiso | Comando(s) que habilita | Por defecto | Grupo recomendado |
|---|---|---|---|
| `cornetajbl.use` | Acceso base (craftear, abrir paneles y usar cornetas) | `true` | `default` |
| `cornetajbl.quemar` | `/corneta quemar <enlace o nombre>` | `true` | `default` |
| `cornetajbl.recetas` | `/corneta recetas` | `true` | `default` |
| `cornetajbl.menu` | `/corneta menu` | `true` | `default` |
| `cornetajbl.volumen` | `/corneta volumen <0-100>` | `true` | `default` |
| `cornetajbl.parar` | `/corneta parar` | `true` | `default` |
| `cornetajbl.spotify` | `/corneta spotify <estado\|vincular\|desvincular\|nombre\|token\|conectar\|codigo\|listo\|espejo\|desconectar>` | `true` | `default` o `vip` |
| `cornetajbl.admin` | `/corneta admin <dar\|reload\|oauth>` y administrar cornetas ajenas | `op` | `admin` / `owner` |

---

## 2. Cómo agregarlos rápido en la consola o chat

### Grupo `default` (todos los jugadores)
```text
/lp group default permission set cornetajbl.use true
/lp group default permission set cornetajbl.quemar true
/lp group default permission set cornetajbl.recetas true
/lp group default permission set cornetajbl.menu true
/lp group default permission set cornetajbl.volumen true
/lp group default permission set cornetajbl.parar true
/lp group default permission set cornetajbl.spotify true
```

*(Si quieres que Spotify personal sea **solo para VIP**, usa `false` en `default` y `true` en `vip`)*:
```text
/lp group default permission set cornetajbl.spotify false
/lp group vip permission set cornetajbl.spotify true
```

### Grupo `admin` / `owner`
```text
/lp group admin permission set cornetajbl.admin true
```

---

## 3. Cómo agregarlos en el editor web (`/lp editor`)
1. Ejecuta `/lp editor` en el servidor y abre el enlace.
2. Selecciona el grupo (`default`, `vip` o `admin`).
3. En la barra de **Add permissions**, pega cada nodo de la tabla de arriba con valor `true` (o `false` si quieres bloquear uno específico).
4. Haz clic en **Apply** / copia el comando que genera la página y ejecútalo en la consola del servidor.
