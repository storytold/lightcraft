#!/usr/bin/env bash
set -euo pipefail

shared=shared-print/crates/print/examples/print_acceptance/cups_capture.sh
anchor='timeout 20s "$harness" list | tee "$results/discovery.log"'
grep -Fxq "$anchor" "$shared"
awk -v anchor="$anchor" '$0 == anchor { exit } { print }' "$shared" > "$RUNNER_TEMP/lightcraft-cups-setup.sh"
source "$RUNNER_TEMP/lightcraft-cups-setup.sh" "$1" "$PWD/lightcraft-print-output"
timeout 20s lpadmin -h "$CUPS_SERVER" -d "$queue"
test -z "$(timeout 10s lpstat -W all -o "$queue")"

for case in letter-color a4-gray; do
    sudo -n install -m 0600 /dev/null "$capture"
    LIGHTCRAFT_CAPTURE_CASE=$case timeout 130s "$harness" --ignored --nocapture selected_photo_reaches_the_private_cups_queue 2>&1 | tee "$results/$case.log"
    grep -Fq '1 passed' "$results/$case.log"
    job=$(sed -nE 's/^.*LIGHTCRAFT_RECEIPT=.*(craft-print-capture-[0-9]+).*$/\1/p' "$results/$case.log")
    [[ "$job" =~ ^craft-print-capture-[0-9]+$ ]]
    for elapsed in {1..60}; do
        timeout 10s lpstat -W completed -o "$queue" > "$results/completed-jobs.log"
        if awk -v id="$job" '$1 == id { seen=1 } END { exit !seen }' "$results/completed-jobs.log" && sudo -n test -s "$capture"; then
            sudo -n cat "$capture" > "$results/$case.pdf"
            break
        fi
        sleep 1
    done
    pdfinfo "$results/$case.pdf" > "$results/$case.pdfinfo"
    pdftoppm -r 36 -singlefile "$results/$case.pdf" "$results/$case"
done
test "$(wc -l < "$results/completed-jobs.log")" -eq 2
python3 - "$results" <<'PY' | tee "$results/render-summary.txt"
from pathlib import Path
import re,sys
root=Path(sys.argv[1])
for name,expected in [('letter-color',(612,792)),('a4-gray',(595,842))]:
    info=(root / f'{name}.pdfinfo').read_text()
    assert re.search(r'^Pages:\s+1$',info,re.M),info
    size=re.search(r'^Page size:\s+([\d.]+) x ([\d.]+) pts',info,re.M)
    assert size and all(abs(float(a)-b) < 1.2 for a,b in zip(size.groups(),expected)),info
    magic,w,h,top,raw=(root / f'{name}.ppm').read_bytes().split(maxsplit=4)
    assert magic==b'P6' and top==b'255' and len(raw)==3*int(w)*int(h)
    pixels=list(zip(raw[::3],raw[1::3],raw[2::3]))
    marks=sum(max(p)<220 for p in pixels)
    colored=sum(max(p)-min(p)>15 for p in pixels)
    assert marks>500,(name,marks)
    if name=='letter-color':
        assert colored>500,(name,colored)
    else:
        assert colored==0,(name,colored)
    print(f'{name}: {size.group(1)} × {size.group(2)} pt, {marks} marked pixels, {colored} colour pixels')
PY
