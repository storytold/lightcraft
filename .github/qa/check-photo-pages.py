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
