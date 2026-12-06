<div align="center">
  <img src="images/omenspace.png" alt="Logo de OMEN Space" width="110" />

  # OMEN Space

  **Centro de control nativo en Linux para portátiles HP OMEN, Victus y Transcend.**  
  Escrito íntegramente en **Rust** con **GTK4 y Libadwaita** para un rendimiento instantáneo y mínimo consumo.

  <p>
    <a href="https://github.com/yunusemreyl/omen-space/releases/latest">
      <img src="https://img.shields.io/badge/Versi%C3%B3n-v2.7.0-e11d48?style=flat-square" alt="Versión v2.7.0" />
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
| **Rendimiento y Refrigeración** | Perfiles térmicos `Eco`, `Balanced` y `Performance`; modos de ventilador `Auto`, `Max`, curvas independientes para CPU y GPU con botón rápido **Nuevo preajuste**, delegación al **EC**, limpieza de polvo y barra de telemetría inferior fija sin cajas (`CPU`, `GPU`, `RAM`, `NVMe`, `Batería`). |
| **Monitor del Sistema** | Gráficos en tiempo real de 60 s con selector **Potencia / Temp / Carga** para CPU y GPU, barra resumen de potencia y modos activos, uso por disco, panel dedicado de **Batería y energía** y metadatos de firmware (`OS`, `BIOS`, `EC`, `NVIDIA`). |
| **Energía y Batería** | Limitador de carga de batería HP WMI `0x2B` / nativo con histéresis (`stop`/`start`, protección apagado `hold` y bypass único al 100 %), límites Intel RAPL `PL1`/`PL2`, `TCC Offset`, undervolt por MSR (`UV_LOCK`), GPU Dynamic Boost y ajustes AMD Ryzen SMU. |
| **Selector de Gráficos (MUX y PRIME)** | Cambio validado por hardware entre **Hybrid (MSHybrid)**, **Discrete (dGPU)**, **Advanced Optimus** e **Integrated**, enrutamiento de pantallas, estado pasivo `D3cold` y copia rápida de **PRIME Offload**. |
| **RGB Studio** | Iluminación RGB de 4 zonas, zona única (Victus), barra de luz frontal, Desktop RGB y teclado por tecla HID (Darfon `0d62:54bf` / `0d62:30bf` y Primax `0xFF13`) con vista previa sincronizada, preajustes por tecla guardados, calibración física y distribución EN/DE/TR-Q/IT. |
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

## Novedades en v2.7.0

- **Migración completa del controlador a `/sys/class/leds` (`#419`, `#442`, `#443`):** Migra la iluminación RGB del teclado y barra de luz en `hp-omen-extra` a `led-class-multicolor` con agrupación WMI de 12 ms, restaura el control de brillo del escritorio vía `omen::kbd_backlight`, mantiene animaciones de 40 ms, corrige la barra de luz en OMEN MAX por tecla y añade soporte per-key HID para `8D41` (`#451`).
- **Traducción al italiano (`Italiano (IT)`) y teclado IT (`#454`):** Traducción completa de `omen-gui` y `omen-overlay` al italiano y distribución física `IT` en RGB Studio (contribución de [@has2903](https://github.com/has2903)).
- **Edición interactiva de curvas de ventilador (`#456`):** Doble clic para añadir puntos (2–16), clic derecho para eliminarlos y arrastre horizontal/vertical entre temperaturas vecinas en Rendimiento y el editor de preajustes ([@has2903](https://github.com/has2903)).
- **Actualizador por canal (`#447`, `#449`):** Separa los canales `stable` (etiquetas de lanzamiento) y `canary` (commits de `main`) en `setup.sh`, `install.sh`, `omen-gui` y `omen-space-daemon`, actualizando desde `upstream` y preservando etiquetas locales.
- **Correcciones de RGB, dGPU, atajos, iconos y placas (`#444`, `#445`, `#446`, `#448`, `#450`, `#452`, `#453`):** Refresco periódico de colores estáticos per-key, corrección de fallo al cambiar efecto con RGB apagado y persistencia tras apagado del escritorio, omisión de NVML sin clientes activos para mantener `D3cold`, filtro contra `KEY_PLAYCD` (`200`) en auriculares Bluetooth AVRCP, respaldo `Adwaita` para iconos en KDE/Breeze, etiqueta de encendido en Lightbar y verificación de placa `8A4D`.

---

## Anteriormente en v2.6.4

- **Prevención y recuperación automática frente al límite `0 W` PL1/PL2 (`400 MHz`) (`#435`, `#439`):** Excluye `8D40`, `8D3F`, `8EDF` y `8F21` (junto a `8D2F`/`8EDD`/`8EEC`/`8EEF`) del reinicio `0x29 / 0x00`, elimina ese reinicio del arranque y keep-alive de 90 s, añade detección Intel MSR `0x610` con restauración inmediata + bloqueo automático, suma recuperación continua en el demonio sobre dominios MSR y MMIO (`intel-rapl:0` / `intel-rapl-mmio:0`) y alinea la validación en `SetPowerLimits`.
- **Límites dinámicos por dispositivo en Undervolt, `PL1`/`PL2` y `TCC Offset` (`#437`):** Añade límites por hardware en los 105 perfiles de `boards.json` y adapta dinámicamente los deslizadores y la validación del demonio combinando placa, CPU y telemetría `intel-rapl` / `TCC Offset` / `k10temp`.
- **Traducción a chino simplificado (`简体中文`, `#436`) y READMEs en 4 idiomas (`#438`):** Soporte completo en `omen-gui` y `omen-overlay` por [@Lusty1455](https://github.com/Lusty1455) y documentación sincronizada en **English / Türkçe / Español / 简体中文**.
- **Soporte verificado para HyperX OMEN 16-ap1xxx (`8F21`, `#430`) y `8D40`:** Añade `8F21` (`platform_profile`, GPU Dynamic Boost, doble ventilador WMI, MUX y RGB de 4 zonas) y actualiza MUX/RGB/BIOS `F.14` para `8D40`.
- **Backend `/sys/class/leds` (`#419`, `#431`), tiempo de batería restante, avisos `ToastOverlay` (`#432`) y mejoras en CLI RGB (`#433`):** Control LED multicolor estándar con cesión de `uleds`, estimación suavizada de batería, notificaciones en la GUI y parámetros opcionales corregidos en `omen-cli rgb set-global` y `fetch`.

---

## Anteriormente en v2.6.3

- **Notificación de actualización en la barra lateral (`#427`):** `omen-gui` comprueba actualizaciones en segundo plano y muestra una notificación discreta en la barra lateral izquierda cuando hay una nueva versión o commit; al hacer clic navega directamente a **Ajustes → Actualizaciones** y se sincroniza tras actualizaciones, recargas e idiomas (TR/EN/ES/ZH).
- **Copia de seguridad y restauración (`#420`, `#421`):** Exporta e importa todas las preferencias del demonio, la GUI y los preajustes en un único archivo JSON desde **Ajustes → Copia de seguridad y restauración**, `omen-cli system export-settings|import-settings` o D-Bus `org.hp.omen.Settings`, con validación previa, protección por placa/CPU para ajustes de CPU y respaldo automático.
- **Activador Feral GameMode y perfiles de aplicaciones (`#410`, `#413`, `#414`):** Cambia automáticamente el perfil térmico y los ventiladores mientras un juego usa `gamemoded` (`--gamemode-watch`, `omen-cli power gamemode`) y corrige la traducción de etiquetas `"Eco"` y modos de ventilador en Perfiles de Apps.
- **Protección DKMS, botón Reparar, sincronización `uleds` y respaldo de batería (`#405`–`#408`):** Instalación build-first del controlador con **Ajustes → Actualizaciones → Reparar**, sincronización de retroiluminación de teclado vía `uleds`, lectura de `cTGP`/`Boost` en `omen-cli fetch` y respaldo seguro a `auto` cuando el firmware rechaza `hold` (`0x2B`).
- **Correcciones en `8EDD` PL1/PL2 0W, inicio en `8D88`, placas `88F7`/`8C2F`, GPU AMD discreta y efectos RGB (`#404`, `#409`, `#412`, `#415`, `#416`, `#428`):** Evita el límite 0W en `8EDD`/`8EEC`/`8EEF`, omite directorios `platform-profile`, optimiza el arranque (~18 s → rápido en `8D88`), verifica `88F7` y `8C2F`, prioriza GPUs AMD discretas sin despertar D3cold y mejora `Reactive`, liberación Primax y patrones `Starlight`/`Raindrop`/`Ripple`.

---

## Anteriormente en v2.6.2

- **Sincronización de energía en Rendimiento y modo Eco por batería opcional (`#398`):** Se trasladó el cambio automático a Eco directamente a la página **Rendimiento** como **Sincronizar con el estado de la batería** (desactivado por defecto) junto a **Sincronizar con la gestión de energía del sistema** (`SetSystemPowerSync`, `omen-cli power system-sync on|off`). Cuando `TLP` o `auto-cpufreq` está activo o habilitado, el interruptor se oculta y muestra qué gestor controla la energía del sistema.
- **Renderizado nativo en cuadrícula `LampArray` y corrección de columnas (`#401`):** Los efectos RGB por software ahora se renderizan directamente sobre la cuadrícula física `(x, y)` de `LampArray`, eliminando las columnas apagadas en OMEN MAX 16 (`8D88`, 120 LEDs en 6×20) y corrigiendo el redondeo de columnas en `KEY_COORDS`.
- **Correcciones en Primax McuSDK2 (`0461:4F03`) (`#364`):** `plan_primax_packets` ahora envía las 9 páginas R/G/B ordenadas terminando en el cierre `0x07` chunk 2 ante cualquier cambio (corrigiendo efectos congelados y colores `B == 0` en `Reactive`/`Breathing`/`Blinking` sin tráfico en reposo), usa `Notify::notify_one()` para no perder pulsaciones en `evdev`, y sincroniza el desplegable de efectos con **Per-Key Custom** al pintar teclas o zonas individuales.
- **Soporte verificado para Victus 15-fb2xxx (`8D07`) (`#399`, `#402`) y perfil `"custom"` (`#400`):** Se añadió la placa `8D07` a `driver/hp-wmi.c` y `boards.json` (`verified_boards`) e se integró el PR `#400` de [@Dmitriy-Romanov](https://github.com/Dmitriy-Romanov) para leer el perfil `"custom"` del firmware como `"balanced"`.

---

## Documentación y Seguridad

- **[Registro de cambios](CHANGELOG.md)** · **[Política de seguridad](SECURITY.md)** · **[Guía de instalación](docs/INSTALACION.es.md)**

---

## Licencia

Distribuido bajo la licencia **GPL-3.0**.  
*OMEN Space es un proyecto independiente de código abierto y no está afiliado ni respaldado por HP Inc.*
