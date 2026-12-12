import { useSyncExternalStore } from 'react';
import { getToastsSnapshot, pauseToast, resumeToast, subscribeToasts, toast, type ToastType } from './toastStore';

const ToastIcon = ({ type }: { type: ToastType }) => {
  switch (type) {
    case 'success':
      return (
        <svg viewBox="0 0 20 20" width="16" height="16" fill="none" aria-hidden="true">
          <path
            d="M5 10.5l3.2 3.2L15 7"
            stroke="currentColor"
            strokeWidth="2.1"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      );
    case 'error':
      return (
        <svg viewBox="0 0 20 20" width="16" height="16" fill="none" aria-hidden="true">
          <path d="M6.5 6.5l7 7M13.5 6.5l-7 7" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" />
        </svg>
      );
    case 'warning':
      return (
        <svg viewBox="0 0 20 20" width="16" height="16" fill="none" aria-hidden="true">
          <path d="M10 6.2v4.6M10 13.8h.01" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" />
        </svg>
      );
    case 'info':
      return (
        <svg viewBox="0 0 20 20" width="16" height="16" fill="none" aria-hidden="true">
          <path d="M10 9v5M10 6.2h.01" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" />
        </svg>
      );
  }
};

/**
 * Top-center notification stack styled like a mobile banner.
 * Mounted once at the App root so toasts float above modals and never
 * cause re-renders in views or memoized cards.
 */
export const ToastViewport = () => {
  const toasts = useSyncExternalStore(subscribeToasts, getToastsSnapshot);

  return (
    <div className="toast-viewport" aria-label="Notifications">
      {toasts.map((item) => (
        <div
          key={item.id}
          className={`toast-item toast-item--${item.type}${item.state === 'exiting' ? ' toast-item--exiting' : ''}`}
          role={item.type === 'error' ? 'alert' : 'status'}
          aria-live={item.type === 'error' ? 'assertive' : 'polite'}
          data-bump={item.bump}
          onMouseEnter={() => pauseToast(item.id)}
          onMouseLeave={() => resumeToast(item.id)}
        >
          <span className="toast-icon" aria-hidden="true">
            <ToastIcon type={item.type} />
          </span>
          <span className="toast-message">{item.text}</span>
          {item.action && (
            <button
              type="button"
              className="toast-action"
              onClick={() => {
                item.action?.onClick();
                toast.dismiss(item.id);
              }}
            >
              {item.action.label}
            </button>
          )}
          <button
            type="button"
            className="toast-close"
            aria-label="Dismiss notification"
            onClick={() => toast.dismiss(item.id)}
          >
            &times;
          </button>
        </div>
      ))}
    </div>
  );
};
