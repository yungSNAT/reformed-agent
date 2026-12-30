"""Native macOS controls. Only walk the launched window and post to its PID."""

import ctypes as c
import time
from functools import lru_cache

P, I, B, L = c.c_void_p, c.c_int, c.c_bool, c.c_long
CF = c.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
AX = c.CDLL("/System/Library/Frameworks/ApplicationServices.framework/ApplicationServices")


def bind(lib, name, returns, *args):
    fn = getattr(lib, name)
    fn.restype, fn.argtypes = returns, args
    return fn


release = bind(CF, "CFRelease", None, P)
retain = bind(CF, "CFRetain", P, P)
type_id = bind(CF, "CFGetTypeID", L, P)
string_id = bind(CF, "CFStringGetTypeID", L)()
array_id = bind(CF, "CFArrayGetTypeID", L)()
true = P.in_dll(CF, "kCFBooleanTrue").value
false = P.in_dll(CF, "kCFBooleanFalse").value
string = bind(CF, "CFStringCreateWithCString", P, P, c.c_char_p, I)
decode = bind(CF, "CFStringGetCString", B, P, P, L, I)
count = bind(CF, "CFArrayGetCount", L, P)
at = bind(CF, "CFArrayGetValueAtIndex", P, P, L)
trusted = bind(AX, "AXIsProcessTrusted", B)
application = bind(AX, "AXUIElementCreateApplication", P, I)
get_attr = bind(AX, "AXUIElementCopyAttributeValue", I, P, P, c.POINTER(P))
set_attr = bind(AX, "AXUIElementSetAttributeValue", I, P, P, P)
action = bind(AX, "AXUIElementPerformAction", I, P, P)
timeout = bind(AX, "AXUIElementSetMessagingTimeout", I, P, c.c_float)
keyboard = bind(AX, "CGEventCreateKeyboardEvent", P, P, c.c_uint16, B)
post = bind(AX, "CGEventPostToPid", None, I, P)
UTF8 = 0x08000100
# Virtual keycodes for the US keyboard on the disposable runner.
KEYS = "asdfhgzxcv_bqweryt123465=97-80]ou[ip_lj'k;\\,/nm."


@lru_cache(None)
def name(attribute):
    return string(None, attribute.encode(), UTF8)


def check(code, task):
    if code:
        raise RuntimeError(f"{task} failed with AX error {code}")


class Element:
    def __init__(self, ptr):
        if not ptr:
            raise RuntimeError("Missing AX element")
        self.ptr = ptr

    def __del__(self):
        if getattr(self, "ptr", None):
            release(self.ptr)

    def get(self, attribute):
        result = P()
        status = get_attr(self.ptr, name(attribute), c.byref(result))
        if status in (-25202, -25204, -25205, -25212):
            return None  # Element redrawn, busy or attribute unavailable.
        check(status, attribute)
        return result.value

    def text(self, attribute):
        value = self.get(attribute)
        if not value:
            return ""
        try:
            buf = c.create_string_buffer(4096)
            if type_id(value) == string_id and decode(value, buf, len(buf), UTF8):
                return " ".join(buf.value.decode().split())
            return ""
        finally:
            release(value)

    def enabled(self):
        value = self.get("AXEnabled")
        if not value:
            return False
        try:
            return value != false
        finally:
            release(value)

    def children(self, attribute="AXChildren"):
        value = self.get(attribute)
        if not value:
            return []
        try:
            if type_id(value) != array_id or count(value) > 400:
                raise RuntimeError("Unexpected AX hierarchy")
            return [Element(retain(at(value, i))) for i in range(count(value))]
        finally:
            release(value)

    def press(self):
        check(action(self.ptr, name("AXPress")), "Press")

    def enable(self, attribute):
        check(set_attr(self.ptr, name(attribute), true), attribute)


class Window:
    def __init__(self, process):
        if not trusted():
            raise RuntimeError("Runner lacks Accessibility permission")
        self.process = process
        self.app = Element(application(process.pid))
        check(timeout(self.app.ptr, 2), "Set AX timeout")

    def target(self):
        if self.process.poll() is not None:
            raise RuntimeError("The launched application is no longer running")
        return self.process.pid

    def window(self):
        self.target()
        windows = self.app.children("AXWindows")
        return next((w for w in windows if "Reformed" in w.text("AXTitle")), None)

    @staticmethod
    def matches(item, label, partial, enabled, identifier):
        if enabled and not item.enabled():
            return False
        if identifier and item.text("AXDOMIdentifier") == identifier:
            return True
        for attr in ("AXTitle", "AXDescription", "AXValue", "AXPlaceholderValue"):
            value = item.text(attr)
            if (partial and label in value) or value == label:
                return True
        return False

    def find(self, roles, label="", partial=False, enabled=False, identifier=""):
        current = self.window()
        nodes = [current] if current else []
        for i, item in enumerate(nodes):
            if i > 1500:
                raise RuntimeError("Unexpected AX tree size")
            role = item.text("AXRole")
            if role in roles and self.matches(item, label, partial, enabled, identifier):
                return item
            if role not in ("AXButton", "AXStaticText", "AXTextField", "AXTextArea"):
                nodes.extend(item.children())
        return None

    def text(self, value, partial=False):
        return self.find(("AXStaticText", "AXHeading", "AXText"), value, partial)

    def button(self, label, partial=False, identifier=""):
        return self.find(("AXButton",), label, partial, True, identifier)

    def editor(self):
        return self.find(("AXTextArea", "AXTextField"), "Message", identifier="chat-input")

    def type(self, text):
        box = self.editor()
        if not box or box.text("AXValue"):
            raise RuntimeError("Expected an empty, labelled editor")
        self.app.enable("AXFrontmost")
        box.enable("AXFocused")
        time.sleep(0.15)
        for char in text:
            for down in (True, False):
                event = keyboard(None, KEYS.index(char), down)
                if not event:
                    raise RuntimeError("Could not create key event")
                try:
                    post(self.target(), event)
                finally:
                    release(event)
            time.sleep(0.04)

    def close(self):
        item = self.window()
        if not item:
            raise RuntimeError("Desktop window disappeared")
        Element(item.get("AXCloseButton")).press()
