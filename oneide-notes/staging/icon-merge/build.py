import subprocess
R="/opt/homebrew/bin/rsvg-convert"
def shadow(p):
    return f'<filter id="{p}sh" x="-20%" y="-20%" width="140%" height="150%"><feGaussianBlur in="SourceAlpha" stdDeviation="22"/><feOffset dy="18"/><feComponentTransfer><feFuncA type="linear" slope="0.38"/></feComponentTransfer><feMerge><feMergeNode/><feMergeNode in="SourceGraphic"/></feMerge></filter>'
def plate(p,c1,c2):
    return f'<defs>{shadow(p)}<linearGradient id="{p}pl" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{c1}"/><stop offset="1" stop-color="{c2}"/></linearGradient></defs>\n<rect x="100" y="100" width="824" height="824" rx="185" fill="url(#{p}pl)" filter="url(#{p}sh)"/>'
def B0(p):
    return f'''{plate(p,"#34373d","#202226")}
<defs><clipPath id="{p}a"><rect x="180" y="300" width="420" height="424" rx="140"/></clipPath></defs>
<rect x="180" y="300" width="420" height="424" rx="140" fill="#e9eaee"/>
<rect x="424" y="300" width="420" height="424" rx="140" fill="#7f8592"/>
<g clip-path="url(#{p}a)"><rect x="424" y="300" width="420" height="424" rx="140" fill="#3871e1"/></g>'''
def B1(p):
    return f'''{plate(p,"#26282c","#14151a")}
<rect x="140" y="250" width="500" height="524" rx="215" fill="#ffffff"/>
<rect x="384" y="250" width="500" height="524" rx="215" fill="#aeb3be"/>
<path d="M548 350V690H478V506L396 552V486L492 350Z" fill="#3871e1" stroke="#3871e1" stroke-width="44" stroke-linejoin="round"/>'''
def B2(p):
    return f'''{plate(p,"#34373d","#202226")}
<rect x="156" y="156" width="470" height="470" rx="120" fill="#ffffff"/>
<rect x="398" y="398" width="470" height="470" rx="120" fill="#8a90a0"/>
<rect x="392" y="392" width="240" height="240" rx="64" fill="#3871e1" stroke="#26282c" stroke-width="12"/>
<rect x="486" y="432" width="52" height="160" rx="26" fill="#ffffff"/>'''
def B3(p):
    return f'''{plate(p,"#f6f7f9","#d6d9e0")}
<defs><clipPath id="{p}c"><circle cx="372" cy="512" r="240"/></clipPath></defs>
<circle cx="372" cy="512" r="240" fill="#26282c"/>
<circle cx="652" cy="512" r="240" fill="#8a90a0"/>
<g clip-path="url(#{p}c)"><circle cx="652" cy="512" r="240" fill="#3871e1"/></g>
<path d="M452 438L512 396" stroke="#fff" stroke-width="56" stroke-linecap="round" fill="none"/>
<rect x="484" y="372" width="56" height="268" rx="8" fill="#fff"/>'''
V={'B1':B1,'B2':B2,'B3':B3}
def wrap(i): return f'<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">{i}</svg>\n'
def r(s,o,n): subprocess.run([R,"-w",str(n),"-h",str(n),s,"-o",o],check=True)
allv={'B0':B0,**V}
for k,f in V.items():
    open(f"{k}.svg","w").write(wrap(f("")))
    for n in (1024,64,32): r(f"{k}.svg",f"{k}-{n}.png",n)
sh=['<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="2200" height="1300" viewBox="0 0 2200 1300"><rect width="2200" height="1300" fill="#e9eaee"/>']
for k,f in allv.items(): sh.append(f'<symbol id="s{k}" viewBox="0 0 1024 1024">{f(k.lower())}</symbol>')
for i,k in enumerate(allv):
    ox=60+(i%2)*1090; oy=40+(i//2)*640
    sh.append(f'<use href="#s{k}" x="{ox}" y="{oy}" width="560" height="560"/>')
    for j in range(i): sh.append(f'<circle cx="{ox+640+j*26}" cy="{oy+60}" r="9" fill="#3871e1"/>')
    for yy,bg in ((130,"#f6f7f9"),(290,"#1d1e21")):
        sh.append(f'<rect x="{ox+630}" y="{oy+yy}" width="260" height="130" rx="16" fill="{bg}"/>')
        sh.append(f'<use href="#s{k}" x="{ox+640}" y="{oy+yy+16}" width="80" height="80"/>')
        sh.append(f'<use href="#s{k}" x="{ox+760}" y="{oy+yy+32}" width="40" height="40"/>')
sh.append('</svg>')
open("contact-sheet.svg","w").write("\n".join(sh))
subprocess.run([R,"-w","2200","-h","1300","contact-sheet.svg","-o","contact-sheet.png"],check=True)
