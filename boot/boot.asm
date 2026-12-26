; =====================================================================
;  RostOS Bootloader
;  BIOS -> Kernel von Disk laden -> VBE-Grafikmodus (Linear Framebuffer)
;  -> 64-Bit Long Mode -> Sprung in den Rust-Kernel bei 1 MiB (0x100000)
; =====================================================================

[bits 16]
[org 0x7C00]

%ifndef KERNEL_SECTORS
%define KERNEL_SECTORS 128
%endif

STAGE2_SECTORS  equ 7           ; Bootsektor + 7 Sektoren = 4 KiB Bootloader
BOUNCE_SEG      equ 0x1000      ; Ladepuffer bei 0x10000
KERNEL_ADDR     equ 0x100000    ; Kernel landet bei 1 MiB
PAKET_ADDR      equ 0x8000000   ; Paket (Linux-Bibliotheken) landet bei 128 MiB
BOOTINFO        equ 0x0800      ; Hier legen wir Infos fuer den Kernel ab
VBE_INFO        equ 0x9000
MODE_INFO       equ 0x9400
EDID_BUF        equ 0x9600      ; 128 Byte EDID des Bildschirms
E820_COUNT      equ 0x0900      ; Anzahl Eintraege der Speicherkarte
E820_BUF        equ 0x0A00      ; bis zu 32 Eintraege a 24 Bytes

; ---------------------------------------------------------------------
; Stage 1: Bootsektor (512 Bytes)
; ---------------------------------------------------------------------
start:
    cli
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov sp, 0x7C00
    cld
    sti
    mov [boot_drive], dl

    ; Stage 2 (Sektoren 1..7) nach 0x7E00 laden
    mov word [dap_count], STAGE2_SECTORS
    mov word [dap_off], 0x7E00
    mov word [dap_seg], 0
    mov dword [dap_lba], 1
    call read_disk
    jmp stage2

read_disk:
    mov si, dap
    mov ah, 0x42
    mov dl, [boot_drive]
    int 0x13
    jc disk_error
    ret

disk_error:
    mov si, msg_disk
    call print
hang:
    cli
    hlt
    jmp hang

print:                          ; SI = nullterminierter String
    lodsb
    test al, al
    jz .done
    mov ah, 0x0E
    xor bx, bx
    int 0x10
    jmp print
.done:
    ret

boot_drive: db 0
msg_disk:   db "RostOS: Disk-Fehler", 0

align 4
dap:        db 0x10, 0
dap_count:  dw 0
dap_off:    dw 0
dap_seg:    dw 0
dap_lba:    dq 0

times 440-($-$$) db 0          ; Bootcode muss vor der Partitionstabelle enden
times 70 db 0                   ; Platz fuer Datentraeger-ID + Partitionstabelle
dw 0xAA55

; ---------------------------------------------------------------------
; Stage 2
; ---------------------------------------------------------------------
stage2:
    mov si, msg_loading
    call print

    ; --- A20 aktivieren (Fast A20) ---
    in al, 0x92
    or al, 2
    and al, 0xFE
    out 0x92, al

    ; --- Kernel laden: je 32 Sektoren in einen Puffer bei 0x10000,
    ;     dann per "Unreal Mode" nach 1 MiB+ kopieren ---
    mov ax, [kernel_sectors_cfg]    ; vom Build bzw. Installer eingetragen
    mov [kern_left], ax
    mov dword [dap_lba], 1 + STAGE2_SECTORS
    mov dword [kern_dest], KERNEL_ADDR
.load_loop:
    mov ax, [kern_left]
    test ax, ax
    jz .loaded
    cmp ax, 32
    jbe .count_ok
    mov ax, 32
.count_ok:
    mov [dap_count], ax
    mov word [dap_off], 0
    mov word [dap_seg], BOUNCE_SEG
    push ax
    call read_disk
    call enter_unreal
    pop ax
    sub [kern_left], ax
    movzx eax, ax
    add [dap_lba], eax
    movzx ecx, ax
    shl ecx, 9                  ; Sektoren -> Bytes
    mov esi, BOUNCE_SEG * 16
    mov edi, [kern_dest]
    cld
    a32 rep movsb
    mov [kern_dest], edi
    jmp .load_loop
.loaded:

    ; --- Optional: Paket-Partition (MBR-Typ 0xDA) nach 128 MiB laden ---
    xor eax, eax
    mov [BOOTINFO + 56], eax
    mov [BOOTINFO + 60], eax
    mov [BOOTINFO + 64], eax
    mov [BOOTINFO + 68], eax
    mov si, 0x7C00 + 446
    mov cx, 4
.find_pak:
    cmp byte [si + 4], 0xDA
    je .found_pak
    add si, 16
    loop .find_pak
    jmp .pak_done
.found_pak:
    mov eax, [si + 8]
    mov [dap_lba], eax
    mov dword [dap_lba + 4], 0
    mov eax, [si + 12]
    mov [pak_left], eax
    shl eax, 9
    mov [BOOTINFO + 64], eax
    mov dword [BOOTINFO + 56], PAKET_ADDR
    mov dword [kern_dest], PAKET_ADDR
.pak_loop:
    mov eax, [pak_left]
    test eax, eax
    jz .pak_done
    cmp eax, 32
    jbe .pak_cnt
    mov eax, 32
.pak_cnt:
    mov [dap_count], ax
    mov word [dap_off], 0
    mov word [dap_seg], BOUNCE_SEG
    push eax
    call read_disk
    call enter_unreal
    pop eax
    sub [pak_left], eax
    add [dap_lba], eax
    mov ecx, eax
    shl ecx, 9
    mov esi, BOUNCE_SEG * 16
    mov edi, [kern_dest]
    cld
    a32 rep movsb
    mov [kern_dest], edi
    jmp .pak_loop
.pak_done:

    ; --- Speicherkarte vom BIOS holen (E820) ---
    xor ebx, ebx
    mov di, E820_BUF
    xor bp, bp
.e820:
    mov eax, 0xE820
    mov edx, 0x534D4150         ; 'SMAP'
    mov ecx, 24
    mov dword [di + 20], 1
    int 0x15
    jc .e820_done
    cmp eax, 0x534D4150
    jne .e820_done
    inc bp
    add di, 24
    cmp bp, 32
    jae .e820_done
    test ebx, ebx
    jnz .e820
.e820_done:
    movzx eax, bp
    mov [E820_COUNT], eax
    ; BootInfo v2: Zeiger auf Speicherkarte, Anzahl, Flags
    mov [BOOTINFO + 32], eax
    mov dword [BOOTINFO + 20], 0
    mov dword [BOOTINFO + 24], E820_BUF
    mov dword [BOOTINFO + 28], 0
    mov dword [BOOTINFO + 36], 0
    mov dword [BOOTINFO + 40], 0
    mov dword [BOOTINFO + 44], 0
    mov dword [BOOTINFO + 48], 0
    mov dword [BOOTINFO + 52], 0

    ; --- VBE: Grafikmodus mit Linear Framebuffer suchen ---
    mov dword [VBE_INFO], 'VBE2'
    mov ax, 0x4F00
    mov di, VBE_INFO
    int 0x10
    cmp ax, 0x004F
    jne no_vbe

    mov si, [VBE_INFO + 14]     ; Far-Pointer auf Modusliste
    mov ax, [VBE_INFO + 16]
    mov fs, ax

    ; 1. Native Aufloesung des Bildschirms per EDID (DDC) erfragen und nehmen,
    ;    wenn die Grafikkarte sie anbietet (bis 3840x2400)
    push si
    mov ax, 0x4F15
    mov bl, 0x01
    xor cx, cx
    xor dx, dx
    mov di, EDID_BUF
    int 0x10
    pop si
    cmp ax, 0x004F
    jne .no_edid
    cmp dword [EDID_BUF], 0xFFFFFF00   ; EDID-Kopf 00 FF FF FF ...
    jne .no_edid
    movzx ax, byte [EDID_BUF + 56]
    movzx dx, byte [EDID_BUF + 58]
    and dx, 0xF0
    shl dx, 4
    or ax, dx
    cmp ax, 640
    jb .no_edid
    cmp ax, 3840
    ja .no_edid
    mov [want_w], ax
    movzx ax, byte [EDID_BUF + 59]
    movzx dx, byte [EDID_BUF + 61]
    and dx, 0xF0
    shl dx, 4
    or ax, dx
    cmp ax, 480
    jb .no_edid
    cmp ax, 2400
    ja .no_edid
    mov [want_h], ax
    call find_mode
    jnc .set_mode
.no_edid:
    ; 2. Sonst: sichere Liste von gross nach klein (bis Full HD, das kann fast jeder Bildschirm)
    mov word [mode_ptr], mode_list
.next_mode:
    mov di, [mode_ptr]
    mov ax, [di]
    test ax, ax
    jz no_vbe
    mov [want_w], ax
    mov ax, [di + 2]
    mov [want_h], ax
    call find_mode
    jnc .set_mode
    add word [mode_ptr], 4
    jmp .next_mode
.set_mode:
    or bx, 0x4000               ; Linear Framebuffer anfordern
    mov ax, 0x4F02
    int 0x10
    cmp ax, 0x004F
    jne no_vbe

    ; --- Ab hier: keine BIOS-Aufrufe mehr ---
    cli

    ; Seitentabellen 0x1000-0x6FFF nullen
    xor ax, ax
    mov es, ax
    mov di, 0x1000
    mov cx, 0x3000
    rep stosw

    ; PML4[0] -> PDPT, PDPT[0..3] -> 4 Page Directories
    mov dword [0x1000], 0x2003
    mov dword [0x2000], 0x3003
    mov dword [0x2008], 0x4003
    mov dword [0x2010], 0x5003
    mov dword [0x2018], 0x6003

    ; 2048 x 2-MiB-Seiten = erste 4 GiB identisch abbilden
    mov di, 0x3000
    mov eax, 0x83               ; present | writable | huge
    mov cx, 2048
.pd_loop:
    mov dword [di], eax
    mov dword [di + 4], 0
    add eax, 0x200000
    add di, 8
    loop .pd_loop

    lgdt [gdt_desc]

    mov eax, cr4
    or eax, (1 << 5) | (1 << 9) | (1 << 10)   ; PAE, OSFXSR, OSXMMEXCPT (SSE)
    mov cr4, eax

    mov eax, 0x1000
    mov cr3, eax

    mov ecx, 0xC0000080         ; EFER
    rdmsr
    or eax, (1 << 8)            ; Long Mode Enable
    wrmsr

    mov eax, cr0
    and eax, ~(1 << 2)          ; EM aus (FPU/SSE erlauben)
    or eax, (1 << 31) | (1 << 1) | (1 << 0)   ; Paging, MP, Protected Mode
    mov cr0, eax

    jmp 0x08:long_mode

no_vbe:
    mov si, msg_vbe
    call print
    jmp hang

; Unreal Mode: kurz in den Protected Mode, Segmentgrenzen auf 4 GiB setzen,
; zurueck in den Real Mode. Danach koennen wir mit 32-Bit-Adressen ueber 1 MiB schreiben.
enter_unreal:
    cli
    lgdt [gdt_desc]
    mov eax, cr0
    or al, 1
    mov cr0, eax
    jmp short .pm
.pm:
    mov bx, 0x10
    mov ds, bx
    mov es, bx
    and al, 0xFE
    mov cr0, eax
    jmp short .rm
.rm:
    xor bx, bx
    mov ds, bx
    mov es, bx
    sti
    ret

; Sucht in der VBE-Modusliste einen 32-Bit-Modus want_w x want_h mit LFB.
; Ergebnis: CF=0 und BX = Modusnummer, Infos in BOOTINFO.
find_mode:
    push si
.next:
    mov cx, [fs:si]
    add si, 2
    cmp cx, 0xFFFF
    je .fail
    push cx
    push si
    mov ax, 0x4F01
    mov di, MODE_INFO
    int 0x10
    pop si
    pop cx
    cmp ax, 0x004F
    jne .next
    mov ax, [MODE_INFO]
    and ax, 0x0091              ; unterstuetzt | Grafik | LFB
    cmp ax, 0x0091
    jne .next
    mov ax, [MODE_INFO + 0x12]
    cmp ax, [want_w]
    jne .next
    mov ax, [MODE_INFO + 0x14]
    cmp ax, [want_h]
    jne .next
    cmp byte [MODE_INFO + 0x19], 32
    jne .next

    mov bx, cx
    mov eax, [MODE_INFO + 0x28]
    mov [BOOTINFO + 0], eax     ; Framebuffer-Adresse
    movzx eax, word [MODE_INFO + 0x10]
    mov [BOOTINFO + 4], eax     ; Bytes pro Zeile
    movzx eax, word [want_w]
    mov [BOOTINFO + 8], eax
    movzx eax, word [want_h]
    mov [BOOTINFO + 12], eax
    mov dword [BOOTINFO + 16], 'ROST'
    pop si
    clc
    ret
.fail:
    pop si
    stc
    ret

kern_left:   dw 0
pak_left:    dd 0
align 4
kern_dest:   dd 0
want_w:      dw 0
want_h:      dw 0
msg_loading: db "RostOS wird geladen...", 13, 10, 0
mode_ptr:    dw 0
mode_list:   dw 1920, 1080, 1680, 1050, 1600, 900, 1440, 900, 1366, 768, 1280, 1024
             dw 1280, 800, 1280, 720, 1024, 768, 800, 600, 640, 480, 0
msg_vbe:     db "Kein passender Grafikmodus (VBE) gefunden", 0

align 8
gdt:
    dq 0
    dq 0x00AF9A000000FFFF       ; 64-Bit Code
    dq 0x00CF92000000FFFF       ; Daten
gdt_end:
gdt_desc:
    dw gdt_end - gdt - 1
    dd gdt

; ---------------------------------------------------------------------
; 64-Bit
; ---------------------------------------------------------------------
[bits 64]
long_mode:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    xor ax, ax
    mov fs, ax
    mov gs, ax
    mov rsp, 0x90000
    fninit
    mov rdi, BOOTINFO           ; 1. Argument fuer _start
    mov rax, KERNEL_ADDR
    call rax
.halt:
    cli
    hlt
    jmp .halt

; Feste Stelle ganz am Ende von Stage 2: Kernelgroesse in Sektoren.
; Der Installer in RostOS sucht 'RKSC' und traegt hier die Groesse ein.
times 512 * (1 + STAGE2_SECTORS) - 8 - ($ - $$) db 0
db 'RKSC'
kernel_sectors_cfg: dd KERNEL_SECTORS
