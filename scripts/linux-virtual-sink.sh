#!/usr/bin/env bash
# Linux (PipeWire) : crée une sortie virtuelle « AudioBridge ». Les applis qui jouent
# dessus sont capturées via son « monitor » et envoyées au Mac.
# À n'utiliser que si c'est le Linux qui ENVOIE le son.
set -e
pactl list short sinks | grep -q audiobridge || \
  pactl load-module module-null-sink sink_name=audiobridge sink_properties=device.description=AudioBridge
echo "Sortie virtuelle prête. Choisis « AudioBridge » comme sortie, puis :"
echo "  PULSE_SOURCE=audiobridge.monitor audiobridge send --device pulse"
