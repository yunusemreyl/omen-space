<div align="center">
  <img src="images/omenspace.png" alt="Logo de OMEN Space" width="110" />

  # OMEN Space

  **Centro de control nativo en Linux para portátiles HP OMEN, Victus y Transcend.**  
  Escrito íntegramente en **Rust** con **GTK4 y Libadwaita** para un rendimiento instantáneo y mínimo consumo.

  <p>
    <a href="https://github.com/yunusemreyl/omen-space/releases/latest">
      <img src="https://img.shields.io/badge/Versi%C3%B3n-v2.8.1-e11d48?style=flat-square" alt="Versión v2.8.1" />
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/Licencia-GPL--3.0-10b981?style=flat-square" alt="Licencia" />
    </a>
    <img src="https://img.shields.io/badge/Lenguaje-Rust-f97316?style=flat-square" alt="Rust" />
    <img src="https://img.shields.io/badge/Interfaz-GTK4%20%2B%20Libadwaita-3b82f6?style=flat-square" alt="GTK4" />
  </p>

  <p>
    <a href="README.md">English</a> · <a href="README.tr.md">Türkçe</a> · <b>Español</b> · <a href="README.zh-CN.md">简体中文</a>
  </p>

  <br />
  <img src="images/perf.png" width="92%" alt="OMEN Space — Rendimiento y Barra de Telemetría" />
</div>

---

## Descripción general

**OMEN Space** ofrece control total del hardware en Linux mediante un daemon nativo en Rust (~3 MB) y una interfaz moderna en GTK4 + Libadwaita.

| Módulo | Funciones principales |
| :--- | :--- |
| **Rendimiento y Refrigeración** | Perfiles térmicos `Eco`, `Balanced` y `Performance`; botones compactos **Sistema PM** y **Eco Batería** junto al encabezado de modos de rendimiento (con detección de `TLP`/`auto-cpufreq`), modos de ventilador `Auto`, `Max`, curvas independientes para CPU y GPU con botón rápido **Nuevo preajuste**, delegación al **EC**, limpieza de polvo y barra de telemetría inferior fija sin cajas (`CPU`, `GPU`, `RAM`, `NVMe`, `Batería`). |
| **Monitor del Sistema** | Pestañas segmentadas **Hardware \| Red**, barra resumen con potencia, modos activos y velocidad de **Red**; gráficos en tiempo real de 60 s para CPU y GPU, discos, batería, metadatos de firmware (`OS`, `BIOS`, `EC`, `NVIDIA`) y consola opcional **Network Booster** (`CAKE`, prioridad de juegos, `Dual Force` y límites por aplicación). |
| **Energía y Batería** | Limitador de carga de batería HP WMI `0x2B` / nativo con histéresis (`stop`/`start`, protección apagado `hold` y bypass único al 100 %), límites Intel RAPL `PL1`/`PL2`, `TCC Offset`, undervolt por MSR (`UV_LOCK`), GPU Dynamic Boost y ajustes AMD Ryzen SMU. |
| **Selector de Gráficos (MUX y PRIME)** | Cambio validado por hardware entre **Hybrid (MSHybrid)**, **Discrete (dGPU)**, **Advanced Optimus** e **Integrated**, enrutamiento de pantallas, estado pasivo `D3cold` y copia rápida de **PRIME Offload**. |
| **RGB Studio** | Iluminación RGB de 4 zonas, zona única (Victus), barra de luz frontal, Desktop RGB y teclado por tecla HID (Darfon `0d62:54bf` / `0d62:30bf` y Primax `0xFF13`) con vista previa sincronizada, preajustes por tecla guardados, calibración física y detección automática de distribución (`EN`/`DE`/`TR-Q`/`IT`/`ES`). |
| **Control Rápido (`Shift+F2`, configurable)** | Superposición flotante nativa en Libadwaita con atajos de teclado (`1–3`, `Q/W/E`), soporte de teclas en múltiples dispositivos y telemetría en vivo. |
| **Centro de Ajustes Unificado** | Pestañas **General \| Actualizaciones \| Diagnóstico** con volcado completo para GitHub, comprobación OTA + `fwupd` (LVFS) y perfiles automáticos por aplicación. |

---

## Instalación rápida

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --stable
```

Para instalar directamente desde la rama `main` (canary):

```bash
curl -sSL https://raw.githubusercontent.com/yunusemreyl/omen-space/main/install.sh | sudo bash -s -- --canary
```

---

## Galería

<p align="center">
  <img src="images/monitor.png" width="49%" alt="Monitor del Sistema" />
  <img src="images/undervolt.png" width="49%" alt="Energía y Batería" />
</p>
<p align="center">
  <img src="images/mux.png" width="49%" alt="Selector de Gráficos (MUX)" />
  <img src="images/keyboard.png" width="49%" alt="RGB Studio" />
</p>
<p align="center">
  <img src="images/appprofiles.png" width="49%" alt="Gestor de Perfiles" />
  <img src="images/settings.png" width="49%" alt="Ajustes" />
</p>

<details>
<summary><b>Más vistas (Control Rápido, Actualizaciones, Diagnóstico y CLI)</b></summary>
<br />
<p align="center">
  <img src="images/updater.png" width="49%" alt="Ajustes — Actualizaciones" />
  <img src="images/diagnostic.png" width="49%" alt="Ajustes — Diagnóstico" />
</p>
<p align="center">
  <img src="images/overlay.png" width="46%" alt="OMEN Quick Control" />
  <img src="images/cli.png" width="49%" alt="CLI interactiva" />
</p>
</details>

---

## Novedades en v2.8.1

- **Sincronización de energía compacta en Rendimiento:** Se reemplazó el grupo apilado de sincronización por dos botones compactos (**Sistema PM** y **Eco Batería**) junto al encabezado **Modos de rendimiento**, conservando descripciones emergentes y detección de `TLP` / `auto-cpufreq`.
- **Reorganización `Hardware | Red` del Monitor del Sistema:** Se añadieron pestañas segmentadas en el encabezado, celda de velocidad de **Red** en la barra resumen, consola Network Booster en 3 tarjetas independientes con divulgación progresiva, insignias de estado y copia rápida de `omen-cli game-run`, y sondeo ICMP `SysMon.WatchNetwork` limitado a cuando la pestaña **Red** está visible.
- **Detección automática de teclado en RGB Studio:** Se eliminó el selector manual; `KeyboardLayout::detect_system()` detecta automáticamente `EN`, `DE`, `TR-Q`, `IT` o `ES` desde GNOME/GTK, KDE `kxkbrc`, COSMIC, Hyprland/Sway/labwc, `/etc/default/keyboard` / `vconsole.conf` y X11 puro.
- **Protección de suspensión `D3cold` para dGPU híbridas y actualización de dependencias (`#468`–`#473`):** `omen-gui` y `omen-overlay` aplican `GSK_RENDERER=gl` por defecto en equipos híbridos y el demonio evita despertar GPUs en `D3cold` mediante comprobaciones `runtime_status`, guardas DRM y lectura pasiva de especificaciones PCI/hwmon (`zbus 5.19`, `evdev 0.13.2`, `PKGBUILD` y `flake.nix`).

---

## Anteriormente en v2.8.0

- **Suite Network Booster para Linux (`#458`–`#464`, opcional, contribución de [@EttoreCSenatore](https://github.com/EttoreCSenatore)):**
  - **Monitor de red y gráficos (`#459`):** Adaptadores físicos, tasas en directo, latencia/jitter/pérdida ICMP bajo demanda a puerta de enlace e internet (`1.1.1.1`) (`SysMon.WatchNetwork`), gráficos Cairo de 3 minutos y `omen-cli system network`.
  - **Reducir el lag bajo carga (`#460`):** Modelado anti-bufferbloat CAKE + IFB (`omen-ifb0`) opcional con `diffserv4`, protección ante qdisc propios del usuario y reversión automática (`org.hp.omen.Network`, `omen-cli system lag-reduction`).
  - **Prioridad para juegos y detección automática (`#461`, `#464`):** Marca el tráfico de juegos (DSCP CS4 + `ctinfo`) en la tabla aislada `inet omen_space`; detecta automáticamente juegos de Steam (`app-steam-app*`) y Feral GameMode (Heroic/Lutris/Hydra), además del comando `omen-cli game-run` sin privilegios.
  - **Uso y límites por aplicación (`#462`):** Tasas por app en directo mediante unidades `app.slice` con límites configurables de descarga/subida (`omen-cli system apps` / `app-limit`).
  - **Dual Force (`#463`):** Enrutamiento IPv4 por políticas que envía las conexiones de juegos por Ethernet y el resto del tráfico por Wi-Fi, con protección frente a VPN, `rp_filter=1` y conflictos de reglas/tablas (`omen-cli system dual-force`).
- **Corrección de teclas atascadas en Primax `0461:4F03` (`Reactive` / `Ripple`, `#465`, `#385`, `#455`):** Intervalo de 1 ms entre paquetes HID, cadencia de 40 FPS al escribir rápidamente manteniendo el despertar instantáneo desde reposo y un refresco sin caché a los 120 ms tras apagarse para que ninguna tecla quede encendida.

---

## Documentación y Seguridad

- **[Registro de cambios](CHANGELOG.md)** · **[Política de seguridad](SECURITY.md)** · **[Guía de instalación](docs/INSTALACION.es.md)**

---

## Licencia

Distribuido bajo la licencia **GPL-3.0**.  
*OMEN Space es un proyecto independiente de código abierto y no está afiliado ni respaldado por HP Inc.*
