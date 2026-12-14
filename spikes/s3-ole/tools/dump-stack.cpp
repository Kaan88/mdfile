// Read the faulting x64 thread from an offline minidump. No live process is inspected.
#include <windows.h>
#include <dbghelp.h>
#include <algorithm>
#include <cstddef>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <string>
#include <vector>

struct Range {
    DWORD64 address;
    DWORD64 offset;
    DWORD64 size;
};

static std::vector<char> dump;
static std::vector<Range> ranges;

struct Image {
    DWORD64 base;
    DWORD size;
    const BYTE* view;
    const RUNTIME_FUNCTION* functions;
    size_t function_count;
};
static std::vector<Image> images;

static void map_image(const std::filesystem::path& path, DWORD64 base, DWORD size) {
    HANDLE file = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE,
        nullptr, OPEN_EXISTING, 0, nullptr);
    if (file == INVALID_HANDLE_VALUE) return;
    HANDLE mapping = CreateFileMappingW(file, nullptr, PAGE_READONLY | SEC_IMAGE, 0, 0, nullptr);
    CloseHandle(file);
    if (!mapping) return;
    auto* view = static_cast<const BYTE*>(MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0));
    CloseHandle(mapping);
    if (!view) return;
    auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(view);
    auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS64*>(view + dos->e_lfanew);
    if (dos->e_magic != IMAGE_DOS_SIGNATURE || nt->Signature != IMAGE_NT_SIGNATURE ||
        nt->OptionalHeader.Magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC ||
        nt->OptionalHeader.SizeOfImage != size) {
        UnmapViewOfFile(view);
        return;
    }
    const auto& directory = nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_EXCEPTION];
    images.push_back({base, size, view,
        reinterpret_cast<const RUNTIME_FUNCTION*>(view + directory.VirtualAddress),
        directory.Size / sizeof(RUNTIME_FUNCTION)});
}

static void* CALLBACK lookup_function(HANDLE, DWORD64 address) {
    for (const auto& image : images) {
        if (address < image.base || address - image.base >= image.size) continue;
        const auto rva = address - image.base;
        const auto* begin = image.functions;
        const auto* end = begin + image.function_count;
        const auto* ft = std::lower_bound(begin, end, rva,
            [](const RUNTIME_FUNCTION& entry, DWORD64 ip) { return entry.EndAddress <= ip; });
        if (ft != end && ft->BeginAddress <= rva) return const_cast<RUNTIME_FUNCTION*>(ft);
    }
    return nullptr;
}

static DWORD64 CALLBACK lookup_base(HANDLE, DWORD64 address) {
    for (const auto& image : images) {
        if (address >= image.base && address - image.base < image.size) return image.base;
    }
    return 0;
}

template<class T> static const T* stream(ULONG kind) {
    void* data = nullptr;
    ULONG size = 0;
    MINIDUMP_DIRECTORY* entry = nullptr;
    return MiniDumpReadDumpStream(dump.data(), kind, &entry, &data, &size)
        ? static_cast<const T*>(data) : nullptr;
}

static BOOL CALLBACK read_memory(HANDLE, DWORD64 address, void* buffer, DWORD size, DWORD* read) {
    *read = 0;
    for (const Range& range : ranges) {
        if (address < range.address || address - range.address >= range.size) continue;
        auto relative = address - range.address;
        auto offset = range.offset + relative;
        auto count = std::min<DWORD64>(size, range.size - relative);
        if (offset > dump.size() || count > dump.size() - offset) return FALSE;
        std::memcpy(buffer, dump.data() + offset, static_cast<size_t>(count));
        *read = static_cast<DWORD>(count);
        return TRUE;
    }
    for (const auto& image : images) {
        if (address < image.base || address - image.base >= image.size) continue;
        auto offset = address - image.base;
        SIZE_T copied = 0;
        if (!ReadProcessMemory(GetCurrentProcess(), image.view + offset, buffer,
                std::min<DWORD64>(size, image.size - offset), &copied)) return FALSE;
        *read = static_cast<DWORD>(copied);
        return TRUE;
    }
    return FALSE;
}

int wmain(int argc, wchar_t** argv) {
    if (argc != 3) {
        std::fwprintf(stderr, L"Usage: dump-stack <dump> <directory holding the matching exe and pdb>\n");
        return 1;
    }
    std::ifstream input(std::filesystem::path(argv[1]), std::ios::binary);
    dump.assign(std::istreambuf_iterator<char>(input), {});
    if (dump.size() < sizeof(MINIDUMP_HEADER)) return 1;
    auto* exception = stream<MINIDUMP_EXCEPTION_STREAM>(ExceptionStream);
    auto* modules = stream<MINIDUMP_MODULE_LIST>(ModuleListStream);
    auto* threads = stream<MINIDUMP_THREAD_LIST>(ThreadListStream);
    auto* system = stream<MINIDUMP_SYSTEM_INFO>(SystemInfoStream);
    if (!exception || !modules || !threads || !system ||
        system->ProcessorArchitecture != PROCESSOR_ARCHITECTURE_AMD64 ||
        exception->ThreadContext.DataSize < sizeof(CONTEXT) ||
        exception->ThreadContext.Rva > dump.size() - sizeof(CONTEXT)) return 1;
    if (auto* memory = stream<MINIDUMP_MEMORY_LIST>(MemoryListStream)) {
        for (ULONG i = 0; i < memory->NumberOfMemoryRanges; ++i) {
            const auto& item = memory->MemoryRanges[i];
            ranges.push_back({item.StartOfMemoryRange, item.Memory.Rva, item.Memory.DataSize});
        }
    }
    if (auto* memory = stream<MINIDUMP_MEMORY64_LIST>(Memory64ListStream)) {
        auto offset = memory->BaseRva;
        for (ULONG64 i = 0; i < memory->NumberOfMemoryRanges; ++i) {
            const auto& item = memory->MemoryRanges[i];
            ranges.push_back({item.StartOfMemoryRange, offset, item.DataSize});
            offset += item.DataSize;
        }
    }
    for (ULONG i = 0; i < threads->NumberOfThreads; ++i) {
        const auto& stack = threads->Threads[i].Stack;
        ranges.push_back({stack.StartOfMemoryRange, stack.Memory.Rva, stack.Memory.DataSize});
    }
    HANDLE symbols = GetCurrentProcess();
    SymSetOptions(SYMOPT_UNDNAME | SYMOPT_LOAD_LINES | SYMOPT_FAIL_CRITICAL_ERRORS |
        SYMOPT_EXACT_SYMBOLS | SYMOPT_DEFERRED_LOADS | SYMOPT_NO_PROMPTS);
    if (!SymInitializeW(symbols, argv[2], FALSE)) return 2;
    for (ULONG i = 0; i < modules->NumberOfModules; ++i) {
        const auto& module = modules->Modules[i];
        const auto* name = reinterpret_cast<const MINIDUMP_STRING*>(dump.data() + module.ModuleNameRva);
        std::filesystem::path image(std::wstring(name->Buffer, name->Length / sizeof(wchar_t)));
        if (image.filename() == L"s3-ole.exe") image = std::filesystem::path(argv[2]) / image.filename();
        map_image(image, module.BaseOfImage, module.SizeOfImage);
        if (!SymLoadModuleExW(symbols, nullptr, image.c_str(), nullptr,
                module.BaseOfImage, module.SizeOfImage, nullptr, 0)) {
            std::fwprintf(stderr, L"Module load failed for %ls: %lu\n", image.c_str(), GetLastError());
        }
    }
    const auto& record = exception->ExceptionRecord;
    std::printf("Faulting thread %lu, exception %08lx, address %016llx",
        exception->ThreadId, record.ExceptionCode, record.ExceptionAddress);
    for (ULONG i = 0; i < record.NumberParameters; ++i) {
        std::printf(", parameter[%lu]=%llx", i, record.ExceptionInformation[i]);
    }
    std::puts("");
    CONTEXT context{};
    std::memcpy(&context, dump.data() + exception->ThreadContext.Rva, sizeof(context));
    STACKFRAME64 frame{};
    frame.AddrPC = {context.Rip, 0, AddrModeFlat};
    frame.AddrStack = {context.Rsp, 0, AddrModeFlat};
    frame.AddrFrame = {context.Rbp, 0, AddrModeFlat};
    for (unsigned i = 0; i < 80 && frame.AddrPC.Offset; ++i) {
        const auto pc = frame.AddrPC.Offset;
        // Caller PCs are return addresses, so look up the call instruction.
        const auto lookup = i == 0 ? pc : pc - 1;
        alignas(SYMBOL_INFO) char buffer[sizeof(SYMBOL_INFO) + MAX_SYM_NAME]{};
        auto* symbol = reinterpret_cast<SYMBOL_INFO*>(buffer);
        symbol->SizeOfStruct = sizeof(SYMBOL_INFO);
        symbol->MaxNameLen = MAX_SYM_NAME;
        IMAGEHLP_MODULE64 module{};
        module.SizeOfStruct = sizeof(module);
        DWORD64 offset = 0;
        const bool found = SymFromAddr(symbols, lookup, &offset, symbol) != FALSE;
        SymGetModuleInfo64(symbols, lookup, &module);
        if (!found && module.BaseOfImage) offset = lookup - module.BaseOfImage;
        std::printf("%02u %016llx sp %016llx  %s!%s+0x%llx", i, pc,
            frame.AddrStack.Offset, module.ModuleName, found ? symbol->Name : "", offset);
        IMAGEHLP_LINE64 line{};
        line.SizeOfStruct = sizeof(line);
        DWORD displacement = 0;
        if (SymGetLineFromAddr64(symbols, lookup, &displacement, &line)) {
            std::printf(" [%s:%lu]", line.FileName, line.LineNumber);
        }
        std::puts("");
        if (!StackWalk64(IMAGE_FILE_MACHINE_AMD64, symbols, nullptr, &frame, &context,
                read_memory, lookup_function, lookup_base, nullptr)) break;
        if (frame.AddrPC.Offset == pc && i != 0) break;
    }
    SymCleanup(symbols);
    for (const auto& image : images) UnmapViewOfFile(image.view);
}
