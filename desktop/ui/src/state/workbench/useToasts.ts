import { useCallback, useRef, useState } from 'react';

export interface ToastNotice {
  id: number;
  tone: 'info' | 'ok' | 'warn' | 'err';
  message: string;
}

export function useToasts() {
  const [toasts, setToasts] = useState<ToastNotice[]>([]);
  const toastIdRef = useRef(1);

  const pushToast = useCallback((message: string, tone: ToastNotice['tone'] = 'info') => {
    const id = toastIdRef.current++;
    setToasts((prev) => [...prev.slice(-4), { id, tone, message }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((item) => item.id !== id));
    }, 5000);
  }, []);

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((item) => item.id !== id));
  }, []);

  return { toasts, pushToast, dismissToast };
}
