# KUA: Kernel Upgrade App

[English](README.md) | **Español**

Una aplicación sencilla para actualizar o cambiar el kernel de Linux, escrita en Rust.

![KUA con los kernels que se pueden instalar](assets/screenshot.png)

> **Estado: en desarrollo inicial.** KUA muestra, instala y elimina kernels en sistemas basados en
> Debian (`apt`: Debian, Ubuntu, Linux Mint), en Fedora y Nobara (`dnf` 5) y en Arch y sus distribuciones derivadas
> (`pacman`). Si el sistema arranca con GRUB, systemd-boot o Limine, también elige qué kernel
> se inicia.
> Conserva un kernel que sepas que funciona, para poder iniciarlo desde el menú de arranque si uno
> nuevo falla.

## Sistemas compatibles

| Gestor de paquetes | SO | Estado |
|---|---|---|
| `apt` | Debian, Ubuntu, Linux Mint | OK |
| `dnf` 5 | Fedora, Nobara | OK |
| `dnf` 4 | RHEL y compatibles | Todavía no es compatible |
| `pacman` | CachyOS, o Arch y derivadas | OK |

En los sistemas con `dnf` 4, KUA muestra la información del sistema y avisa de que todavía no puede
listar los kernels.

Arquitecturas: x86_64, y x86 si la distribución todavía ofrece un kernel.

No son compatibles: otros gestores de paquetes, las distribuciones inmutables, los contenedores y WSL.
Las máquinas virtuales funcionan.

> **Aviso: gestores de arranque.** KUA instala y elimina kernels, pero son los
> scripts de tu distribución los que los añaden al menú de arranque. Con systemd-boot, Limine, rEFInd u
> otro gestor de arranque, comprueba que el kernel nuevo esté en el menú antes de eliminar uno anterior.
> KUA lo comprueba con systemd-boot, y con `pacman` también para GRUB y Limine, y te avisa después de un
> cambio si el menú no está bien. Elegir el [kernel por defecto](#kernel-por-defecto) solo funciona con GRUB,
> systemd-boot y Limine.
> KUA muestra qué gestor de arranque inició el sistema, o "Desconocido" si no está seguro.

## Descarga

Descarga la última versión desde la
[página de versiones de GitHub](https://github.com/BeastVoid/kua/releases).
Funciona en sistemas x86_64 como Ubuntu 22.04, Linux Mint 21, Debian 12, Fedora 45, Nobara 44 y
versiones posteriores.

### Paquete (recomendado)

1. Descarga el archivo que termina en `.deb`, o en `.rpm` para Fedora y Nobara.
2. Ábrelo con doble clic e instálalo. Si no funciona, o el instalador se cierra sin instalar KUA, abre
   una terminal en la carpeta de descargas y ejecuta `sudo apt install ./KUA-*-x86_64.deb`, o
   `sudo dnf install ./KUA-*-x86_64.rpm` en Fedora.
3. Abre KUA desde el menú de aplicaciones.

Para actualizar KUA, instala el paquete de la versión nueva de la misma manera. Para eliminarlo, ejecuta
`sudo apt remove kua`, o `sudo apt purge kua` para borrar también el registro de los cambios y
[el kernel por defecto](#kernel-por-defecto) que elegiste. En Fedora, ejecuta `sudo dnf remove kua`, que
conserva el registro en `/var/log/kua`.

### Arch y derivadas

> **Aviso: KUA no está en el AUR.** Si allí hay un paquete con su nombre, no es de este proyecto, así que
> no lo instales.

Compila el paquete desde este repositorio. Ejecuta como usuario normal:

```sh
sudo pacman -S --needed base-devel git
git clone --depth 1 https://github.com/BeastVoid/kua.git
cd kua/contrib/release/arch
makepkg -si
```

Esto compila la última versión de KUA, lo que tarda unos minutos. Para actualizar KUA, borra la carpeta
`kua` y vuelve a hacer lo mismo. Para eliminarlo: `sudo pacman -R kua`.

Si `pacman` dice que `kua-helper` ya existe en el sistema de archivos, es que lo instalaste antes desde el
archivo comprimido: elimina primero ese con `sudo sh contrib/install-helper.sh --uninstall`.

### Archivo comprimido

El archivo `.tar.gz` tiene los mismos programas, para usar KUA sin instalar un paquete. Necesita
`libfontconfig1` (`fontconfig` en Fedora) y `pkexec`, que la mayoría de los sistemas ya
tienen.

```sh
tar -xzf KUA-*-x86_64.tar.gz
cd KUA-*-x86_64
sudo sh contrib/install-helper.sh
./kua
```

El penúltimo comando instala [el ayudante](#el-ayudante). Sin él, KUA muestra los kernels, pero no puede
cambiarlos. Vuelve a instalarlo después de descargar una versión nueva. No uses este script si instalaste
el paquete, que tiene su propio ayudante.

Para comprobar una descarga, descarga también su archivo `.sha256` y ejecuta `sha256sum -c` con el nombre
de ese archivo.

## Kernel por defecto

GRUB normalmente inicia el kernel más nuevo. En Arch también puede ser otro, porque los ordena por
nombre. El botón `...` de un kernel
instalado permite cambiarlo:

- **Usar por defecto**: este kernel arranca a partir de ahora, y tiene la etiqueta "Por defecto". Los
  kernels que se instalen después no arrancan por sí solos, tampoco los que traiga una actualización
  del sistema.
- **Iniciar una vez**: este kernel arranca solo en el próximo reinicio.
- **Siempre el más nuevo**: olvida las dos elecciones, y vuelve a valer la configuración del sistema.

KUA no elimina el kernel por defecto. Elige otro antes. Si otro programa lo elimina, GRUB inicia el más
nuevo, y la etiqueta desaparece. La etiqueta solo muestra lo que se eligió con KUA, y no un `GRUB_DEFAULT`
que hayas puesto tú, que vuelve a valer después de "Siempre el más nuevo".

La elección se conserva si eliminas KUA. Para deshacerla a mano:

- Sistemas basados en Debian: `sudo rm /etc/default/grub.d/zz-kua.cfg`, y después `sudo update-grub`.
- Sistemas basados en Arch: borra el mismo archivo, y después ejecuta
  `sudo grub-mkconfig -o /boot/grub/grub.cfg`.
- Fedora y Nobara: `sudo rm /etc/kernel/install.d/96-kua-default.install`. El próximo kernel que se instale
  vuelve a arrancar por defecto. Ese archivo es un pequeño script, que restablece tu elección después de
  cada kernel que se instala.

Para deshacer "Iniciar una vez" a mano: `sudo grub-editenv /boot/grub/grubenv unset next_entry`, o
`sudo grub2-editenv - unset next_entry` en Fedora y Nobara.

En Arch, cada elección vuelve a crear el menú de arranque, como el botón "Actualizar el menú de arranque".

En Nobara, su actualizador elige el kernel nuevo después de cada actualización del kernel, así que vuelve a
elegir el tuyo entonces. KUA no cambia nada mientras una actualización espera su primer reinicio, ni mientras
Nobara inicia por su cuenta su kernel para Easy Anti-Cheat.

Esto necesita un sistema que arranque con GRUB, systemd-boot o Limine, y en los demás el botón no aparece.
"Iniciar una vez" se rechaza si GRUB no puede escribir en el disco de `/boot`, como con LVM, RAID,
cifrado, Btrfs o ZFS, porque entonces el kernel arrancaría siempre.

### Con systemd-boot

KUA guarda la elección con `bootctl`, en la memoria de UEFI, y no escribe archivos. La etiqueta también
muestra un kernel que hayas elegido tú con `bootctl set-default`. Si la entrada del kernel elegido ya no
existe, vuelve a valer la configuración de systemd-boot. Para deshacer las elecciones a mano:
`sudo bootctl set-default ""` y `sudo bootctl set-oneshot ""`.

- En los sistemas basados en Arch cuyas entradas del menú llevan la versión en el nombre, como EndeavourOS,
  una actualización del kernel elegido crea una entrada nueva. Vuelve a elegirlo por defecto entonces.
- Pop!_OS solo mantiene los dos kernels más nuevos en su menú de arranque. KUA puede iniciar cualquiera de
  los dos una vez, pero no por defecto, porque las entradas cambian con cada instalación. Se puede instalar
  un kernel más antiguo, pero no puede arrancar mientras haya dos más nuevos instalados. KUA actualiza ese
  menú después de eliminar un kernel.

### Con Limine

KUA cambia la línea `default_entry` de `limine.conf` por la ruta de la entrada, como
`CachyOS/linux-cachyos-lts`, que sigue siendo correcta cuando se añaden o quitan otros kernels. Un
comentario encima guarda la línea que había antes, y "Siempre el más nuevo" la restablece. Para deshacerlo a
mano, borra las dos líneas y vuelve a escribir la anterior. Si la entrada del kernel elegido ya no existe,
Limine muestra su menú y espera a que elijas.

Si tu sistema registra el hash de `limine.conf` en Limine, como puede hacer CachyOS, KUA ejecuta
`limine-enroll-config` después de cada cambio. "Iniciar una vez" necesita un equipo que arranque con UEFI,
y se rechaza con BIOS.

## Idiomas

Inglés y español. KUA usa el idioma del sistema, y el inglés si es cualquier otro.
Para probar una traducción: `LANGUAGE=es ./target/release/kua`.

Para añadir un idioma, copia `crates/app/lang/es`, traduce las líneas `msgstr` de `kua.po` y añade el
código del idioma a `TRANSLATIONS` en `crates/app/src/language.rs`.

## Compilar desde el código fuente

KUA solo se compila en Linux.

1. Instala Rust 1.96 o posterior con [rustup](https://rustup.rs). Los paquetes de Rust de muchas
   distribuciones son más antiguos, y no pueden compilar KUA.
2. Instala las dependencias de compilación:
   - `apt`: `sudo apt install build-essential pkg-config libfontconfig1-dev`
   - `dnf`: `sudo dnf install gcc pkgconf-pkg-config fontconfig-devel`
   - `pacman`: `sudo pacman -S base-devel fontconfig`
3. En la carpeta del proyecto, ejecuta:

```sh
cargo build --release
./target/release/kua
```

Usa `./target/release/kua --info` para mostrar la información del sistema sin abrir una ventana, y
`./target/release/kua --version` para mostrar la versión. Ejecuta KUA como usuario normal, no como root:
pide la contraseña solo cuando un cambio la necesita.

Ejecuta las pruebas con `cargo test --workspace`.

`sh contrib/release/make.sh` crea los archivos de la versión en un contenedor de Ubuntu 22.04 y los prueba
en contenedores limpios de Ubuntu 22.04, Debian 12 y Fedora 45. Necesita `podman` o `docker`, y los deja en
`target/dist`.

### El ayudante

Cambiar kernels necesita permisos de root. KUA lo hace con `kua-helper`, que pide la contraseña con
`polkit`, así que `pkexec` tiene que estar instalado (lo está en la mayoría de los sistemas de escritorio,
pero quizá no en uno mínimo). Solo acepta unas operaciones fijas, vuelve a revisarlas con las reglas de
seguridad y registra cada cambio en `/var/log/kua/helper.log`. El paquete lo incluye. Para instalarlo desde
tu compilación:

```sh
sudo sh contrib/install-helper.sh
```

Revisar un cambio no necesita root: `kua-helper check remove <paquete>`. Las operaciones son `install`,
`remove`, `set-default` y `start-once` con un paquete, y `always-newest` y `update-menu` sin él.
Para volver a eliminarlo: `sudo sh contrib/install-helper.sh --uninstall`.

#### Con `apt`

Instalar un kernel ejecuta `apt-get install --no-remove`, así que nunca elimina otros paquetes. También
instala los paquetes que tiene el kernel en uso, si se ofrecen para el nuevo: controladores adicionales,
cabeceras (con las que se compilan los controladores DKMS, como el de NVIDIA) y módulos como ZFS.

Los kernels de los backports de Debian obtienen también de ahí lo que necesitan, normalmente un
`linux-base` más nuevo, y la confirmación muestra los paquetes instalados que se van a actualizar. Los
metapaquetes se quedan como están, así que las actualizaciones posteriores no vienen de los backports.

Eliminar un kernel lo purga junto con los paquetes que son solo suyos (sus módulos y cabeceras). Antes se
simula, y se rechaza si `apt` fuera a eliminar algo más, como el metapaquete `linux-image-generic`, que
depende del kernel más nuevo. Las cabeceras que comparten varias variantes se quedan, y
`sudo apt autoremove` las elimina cuando ningún kernel las necesita.

Antes de una instalación, el ayudante pregunta a `apt` cuánto hay que descargar y cuánto ocupa en el
disco, y comprueba con eso el espacio libre. Una vez que empieza, un cambio continúa
aunque cierres KUA o pulses Ctrl+C en su terminal, porque detenerlo a medias puede dejar un kernel que no arranca.

#### Los dos pasos de una instalación

Primero se descarga todo, lo que no cambia nada: puedes cancelarlo, y una conexión que falla o se corta no
causa daños. Cerrar KUA también lo cancela. Después KUA instala lo descargado, y eso no se puede cancelar.

El gestor de paquetes comprueba los paquetes: `apt` con los hashes de sus listas firmadas, y `dnf` y `pacman` con la firma de cada paquete.
KUA nunca desactiva eso. Una descarga sin conexión puede tardar minutos en darse por vencida, porque `dnf`
prueba todos los servidores.

#### Con `dnf`

KUA muestra los kernels normales y los de depuración de Fedora, e instala y elimina juntos todos los
paquetes de un kernel, con los controladores que `akmods` compiló para él. Las dos cosas se simulan antes, y
se rechazan si fueran a eliminar algo más.

`dnf` conserva solo tres kernels de forma predeterminada, y elimina el más antiguo cuando instala otro. KUA
desactiva eso en sus propias instalaciones, pero el próximo `dnf upgrade` con un kernel nuevo vuelve a
aplicar el límite: para conservar más, cambia `installonly_limit` en `/etc/dnf/dnf.conf`.

Fedora inicia el último kernel que se instaló, aunque sea más antiguo, salvo que elijas un
[kernel por defecto](#kernel-por-defecto). `dnf` no avisa si falla la creación
del initramfs, así que KUA comprueba que los archivos del kernel nuevo estén en `/boot`. Un cambio también
descarta una actualización que esté esperando al próximo reinicio.

En Nobara, KUA no muestra ni cambia los kernels `kernel-eac`, hechos para juegos con Easy Anti-Cheat.
Nobara los actualiza, y puede elegirlos para que arranquen por defecto.

Todos los kernels instalados comparten un paquete `kernel-devel-matched`, que trae las cabeceras de cada
kernel nuevo. Cuando KUA elimina el kernel de su versión, cambia el paquete por el de otro kernel
instalado, lo que es una descarga pequeña.

#### Con `pacman`

Cada variante es un paquete, como `linux-lts` o `linux-zen`, y solo se puede tener instalada una versión de
cada una. Por eso KUA instala las variantes que todavía no tienes, con las cabeceras y los controladores que
tiene el kernel en uso, si se ofrecen. Nunca actualiza un kernel, porque Arch solo admite actualizar el
sistema completo: hazlo con `sudo pacman -Syu`.

- Los kernels salen de las listas de paquetes de tu última actualización, que KUA no renueva. Si no se
  encuentra una descarga, o KUA dice que no se puede instalar un kernel, actualiza antes el sistema.
- Una instalación se rechaza si fuera a actualizar otros paquetes instalados, y `pacman` desiste si tuviera
  que eliminar alguno. Una eliminación se rechaza si otro paquete necesita el kernel.
- Después de una actualización, el kernel en uso sigue siendo el anterior hasta que reinicies. KUA muestra
  su paquete con la versión nueva, y no lo elimina.
- `pacman` no avisa si falla el initramfs o el menú de arranque, así que KUA comprueba los archivos del
  kernel y el menú. Con GRUB, Arch no actualiza el menú por sí solo, y este puede seguir iniciando un kernel
  que eliminaste. KUA te lo dice después del cambio, y su botón "Actualizar el menú de arranque", que
  también está debajo de los kernels instalados, vuelve a crear el menú. Se pierden los cambios hechos a mano
  en ese archivo, y el menú que los tenía se guarda como `/boot/grub/grub.cfg.kua-old`. Para hacerlo tú:
  `sudo grub-mkconfig -o /boot/grub/grub.cfg`.
- Los controladores cuyo nombre no depende del kernel, como `nvidia-open`, no se instalan para el nuevo. Usa
  el paquete `-dkms` del controlador, con las cabeceras de cada kernel.
- Si `pacman` se detuvo a medias, deja el archivo `/var/lib/pacman/db.lck`, y todos los cambios fallan. KUA
  nunca lo borra: hazlo tú si no hay otro `pacman` en marcha.

#### Los registros

Lo que mostró el gestor de paquetes en el último cambio está en `~/.local/state/kua/last-change.log`.
Si falla la comprobación anterior a un cambio, el motivo está en `last-check.log`, en la misma carpeta.

Solo root puede leer el registro del ayudante. Cada cambio escribe una línea `start` antes de hacerse, y
una línea `end` con el resultado después. Si no se puede escribir la línea `start`, el cambio no se hace.
Cuando el registro llega a 1 MiB pasa a ser `helper.log.1` y empieza uno nuevo, así que nunca ocupa más de
2 MiB.

## Pruebas

KUA se prueba en seis máquinas virtuales, que cubren todos los gestores de paquetes compatibles:

| Gestor de paquetes | Sistema | Escritorio | Qué se probó |
|---|---|---|---|
| `apt` | Xubuntu 26.10 | Xfce | Todo, incluso instalar y eliminar kernels reales |
| `apt` | LMDE 7 (Debian 13) | Cinnamon | Todo, incluso instalar y eliminar kernels reales |
| `dnf` | Fedora 45 Workstation | GNOME | Todo, incluso instalar y eliminar kernels reales |
| `dnf` | Nobara 44 (basada en Fedora) | KDE Plasma | Todo, incluso instalar y eliminar kernels reales |
| `pacman` | CachyOS (basada en Arch) | KDE Plasma | Todo, incluso instalar y eliminar kernels reales |
| `pacman` | EndeavourOS (basada en Arch), con GRUB y `dracut` | GNOME | Todo, incluso instalar y eliminar kernels reales |

## Hoja de ruta

| Versión | Contenido | Estado |
|---|---|---|
| 0.1 | Preparación del proyecto y detección del sistema | Hecho |
| 0.2 | Interfaz gráfica de solo lectura | Hecho |
| 0.3 | Instalar y eliminar kernels con `apt` | Hecho |
| 0.4 | Compatibilidad con `dnf` y `pacman`, kernel por defecto con GRUB | Hecho |
| 0.5 | Kernel por defecto con systemd-boot, Limine y rEFInd, comprobación de controladores, módulos | Previsto |
| 0.6 | Kernels RC/beta y fuentes alternativas (desactivados de forma predeterminada) | Previsto |
| 1.0 | Versión en AppImage | Previsto |
| 1.1 | Parches personalizados (desactivados de forma predeterminada) | Previsto |
| 1.2 | Fuentes personalizadas (desactivadas de forma predeterminada) | Previsto |

## Contribuir

Los avisos de errores, las preguntas y las sugerencias son bienvenidos.

## Licencia

[GPL-3.0-or-later](LICENSE).
