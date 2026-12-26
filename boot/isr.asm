; RostOS Interrupt-Einsprungpunkte (64-Bit)
; Jeder Interrupt sichert alle Register + SSE-Zustand und ruft isr_dispatch(Frame*) in Rust.
; Der Rust-Code darf den Frame veraendern -> so funktioniert der Taskwechsel.
bits 64
section .text
extern isr_dispatch
global isr_table

isr0:
    push 0
    push 0
    jmp isr_common
isr1:
    push 0
    push 1
    jmp isr_common
isr2:
    push 0
    push 2
    jmp isr_common
isr3:
    push 0
    push 3
    jmp isr_common
isr4:
    push 0
    push 4
    jmp isr_common
isr5:
    push 0
    push 5
    jmp isr_common
isr6:
    push 0
    push 6
    jmp isr_common
isr7:
    push 0
    push 7
    jmp isr_common
isr8:
    push 8
    jmp isr_common
isr9:
    push 0
    push 9
    jmp isr_common
isr10:
    push 10
    jmp isr_common
isr11:
    push 11
    jmp isr_common
isr12:
    push 12
    jmp isr_common
isr13:
    push 13
    jmp isr_common
isr14:
    push 14
    jmp isr_common
isr15:
    push 0
    push 15
    jmp isr_common
isr16:
    push 0
    push 16
    jmp isr_common
isr17:
    push 17
    jmp isr_common
isr18:
    push 0
    push 18
    jmp isr_common
isr19:
    push 0
    push 19
    jmp isr_common
isr20:
    push 0
    push 20
    jmp isr_common
isr21:
    push 21
    jmp isr_common
isr22:
    push 0
    push 22
    jmp isr_common
isr23:
    push 0
    push 23
    jmp isr_common
isr24:
    push 0
    push 24
    jmp isr_common
isr25:
    push 0
    push 25
    jmp isr_common
isr26:
    push 0
    push 26
    jmp isr_common
isr27:
    push 0
    push 27
    jmp isr_common
isr28:
    push 0
    push 28
    jmp isr_common
isr29:
    push 29
    jmp isr_common
isr30:
    push 30
    jmp isr_common
isr31:
    push 0
    push 31
    jmp isr_common
isr32:
    push 0
    push 32
    jmp isr_common
isr33:
    push 0
    push 33
    jmp isr_common
isr34:
    push 0
    push 34
    jmp isr_common
isr35:
    push 0
    push 35
    jmp isr_common
isr36:
    push 0
    push 36
    jmp isr_common
isr37:
    push 0
    push 37
    jmp isr_common
isr38:
    push 0
    push 38
    jmp isr_common
isr39:
    push 0
    push 39
    jmp isr_common
isr40:
    push 0
    push 40
    jmp isr_common
isr41:
    push 0
    push 41
    jmp isr_common
isr42:
    push 0
    push 42
    jmp isr_common
isr43:
    push 0
    push 43
    jmp isr_common
isr44:
    push 0
    push 44
    jmp isr_common
isr45:
    push 0
    push 45
    jmp isr_common
isr46:
    push 0
    push 46
    jmp isr_common
isr47:
    push 0
    push 47
    jmp isr_common
isr129:
    push 0
    push 129
    jmp isr_common
isr64:
    push 0
    push 64
    jmp isr_common
isr255:
    push 0
    push 255
    jmp isr_common
isr128:
    push 0
    push 128
    jmp isr_common
isr_common:
    ; Kam der Interrupt aus einem Programm (Ring 3)? Dann GS auf Kernel umschalten.
    test qword [rsp + 24], 3
    jz .from_kernel
    swapgs
.from_kernel:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    sub rsp, 512
    fxsave64 [rsp]
    mov rdi, rsp
    cld
    ; AC loeschen: sonst koennte ein Programm den Zugriffsschutz SMAP fuer den Kernel ausschalten
    pushfq
    and dword [rsp], ~(1 << 18)
    popfq
    call isr_dispatch
    fxrstor64 [rsp]
    add rsp, 512
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 16
    ; Geht es zurueck in ein Programm? Dann dessen GS wiederherstellen.
    test qword [rsp + 8], 3
    jz .to_kernel
    swapgs
.to_kernel:
    iretq

section .rodata
align 8
isr_table:
    dq isr0
    dq isr1
    dq isr2
    dq isr3
    dq isr4
    dq isr5
    dq isr6
    dq isr7
    dq isr8
    dq isr9
    dq isr10
    dq isr11
    dq isr12
    dq isr13
    dq isr14
    dq isr15
    dq isr16
    dq isr17
    dq isr18
    dq isr19
    dq isr20
    dq isr21
    dq isr22
    dq isr23
    dq isr24
    dq isr25
    dq isr26
    dq isr27
    dq isr28
    dq isr29
    dq isr30
    dq isr31
    dq isr32
    dq isr33
    dq isr34
    dq isr35
    dq isr36
    dq isr37
    dq isr38
    dq isr39
    dq isr40
    dq isr41
    dq isr42
    dq isr43
    dq isr44
    dq isr45
    dq isr46
    dq isr47
    dq isr129
    dq isr64
    dq isr255
    dq isr128
