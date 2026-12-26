; RostOS AP-Trampolin: Startcode fuer weitere CPU-Kerne
; Ein Kern beginnt nach dem Start-IPI im 16-Bit Real Mode an diesem Code
; (Seite unter 1 MiB). Wir schalten direkt in den 64-Bit-Modus und springen in Rust.
; Der Kernel traegt vorher CR3, Stack, Einsprung und Kern-Nummer ein.

[bits 16]
org 0
    jmp short start
    align 8
cr3v:     dq 0          ; Offset 8:  Seitentabelle (PML4, unter 4 GiB)
stackv:   dq 0          ; Offset 16: Stack-Ende fuer diesen Kern
entryv:   dq 0          ; Offset 24: Rust-Funktion ap_entry
cpuv:     dq 0          ; Offset 32: Kern-Nummer
longoff:  dq long64     ; Offset 40: (Info fuer den Kernel) Lage des 64-Bit-Teils
gdtr:     dw 23         ; Offset 48
gdtbase:  dd 0          ; Offset 50: lineare Adresse der GDT (vom Kernel eingetragen)
          dw 0
farjmp:   dd 0          ; Offset 56: lineare Adresse von long64 (vom Kernel eingetragen)
          dw 0x08
eferv:    dw 0x100       ; Offset 62: EFER-Bits (der Kernel ergaenzt NX)
    times 64 - ($ - $$) db 0
gdt:                    ; Offset 64
    dq 0
    dq 0x00AF9A000000FFFF   ; 64-Bit Code
    dq 0x00CF92000000FFFF   ; Daten

start:
    cli
    cld
    mov ax, cs
    mov ds, ax
    o32 lgdt [gdtr]
    mov eax, cr4
    or eax, (1 << 5) | (1 << 9) | (1 << 10)   ; PAE, OSFXSR, OSXMMEXCPT
    mov cr4, eax
    mov eax, [cr3v]
    mov cr3, eax
    mov ecx, 0xC0000080
    rdmsr
    or ax, [eferv]                            ; Long Mode + NX (wie der Hauptkern)
    wrmsr
    mov eax, cr0
    ; Nach INIT ist der Cache aus (CD, NW): einschalten, sonst laeuft der Kern vielfach langsamer.
    ; WP und NE wie auf dem Hauptkern.
    and eax, ~((1 << 2) | (1 << 29) | (1 << 30))
    or eax, (1 << 31) | (1 << 16) | (1 << 5) | (1 << 1) | 1   ; Paging, WP, NE, MP, Protected Mode
    mov cr0, eax
    o32 jmp far [farjmp]

[bits 64]
long64:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov rsp, [rel stackv]
    fninit
    mov rdi, [rel cpuv]
    mov rax, [rel entryv]
    call rax
.halt:
    cli
    hlt
    jmp .halt
