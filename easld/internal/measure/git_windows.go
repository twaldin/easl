package measure

import (
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"unsafe"

	"golang.org/x/sys/windows"
)

type gitProcess struct{ process, job windows.Handle }

func startGit(cmd *exec.Cmd, out, stderr *os.File) (gitProcess, error) {
	if cmd.Err != nil {
		return gitProcess{}, cmd.Err
	}
	path, err := filepath.Abs(cmd.Path)
	if err != nil {
		return gitProcess{}, err
	}
	executable, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return gitProcess{}, err
	}
	line, err := windows.UTF16PtrFromString(windows.ComposeCommandLine(cmd.Args))
	if err != nil {
		return gitProcess{}, err
	}
	var dir *uint16
	if cmd.Dir != "" {
		dir, err = windows.UTF16PtrFromString(cmd.Dir)
		if err != nil {
			return gitProcess{}, err
		}
	}
	var env []uint16
	for _, item := range cmd.Environ() {
		value, err := windows.UTF16FromString(item)
		if err != nil {
			return gitProcess{}, err
		}
		env = append(env, value...)
	}
	env = append(env, 0)

	job, err := windows.CreateJobObject(nil, nil)
	if err != nil {
		return gitProcess{}, err
	}
	var info windows.ProcessInformation
	defer func() {
		if info.Process == 0 {
			windows.CloseHandle(job)
		}
	}()
	limits := windows.JOBOBJECT_EXTENDED_LIMIT_INFORMATION{}
	limits.BasicLimitInformation.LimitFlags = windows.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
	if _, err := windows.SetInformationJobObject(job, windows.JobObjectExtendedLimitInformation, uintptr(unsafe.Pointer(&limits)), uint32(unsafe.Sizeof(limits))); err != nil {
		return gitProcess{}, err
	}
	attrs, err := windows.NewProcThreadAttributeList(2)
	if err != nil {
		return gitProcess{}, err
	}
	defer attrs.Delete()
	// Assign the job at creation, before Git can spawn a child (or the daemon can die).
	const procThreadAttributeJobList = 0x0002000d
	if err := attrs.Update(procThreadAttributeJobList, unsafe.Pointer(&job), unsafe.Sizeof(job)); err != nil {
		return gitProcess{}, err
	}

	null, err := os.Open(os.DevNull)
	if err != nil {
		return gitProcess{}, err
	}
	defer null.Close()
	var inherited [3]windows.Handle
	self := windows.CurrentProcess()
	for i, file := range []*os.File{null, out, stderr} {
		if err := windows.DuplicateHandle(self, windows.Handle(file.Fd()), self, &inherited[i], 0, true, windows.DUPLICATE_SAME_ACCESS); err != nil {
			return gitProcess{}, err
		}
		defer windows.CloseHandle(inherited[i])
	}
	if err := attrs.Update(windows.PROC_THREAD_ATTRIBUTE_HANDLE_LIST, unsafe.Pointer(&inherited), unsafe.Sizeof(inherited)); err != nil {
		return gitProcess{}, err
	}
	startup := windows.StartupInfoEx{
		StartupInfo: windows.StartupInfo{
			Cb: uint32(unsafe.Sizeof(windows.StartupInfoEx{})), Flags: windows.STARTF_USESTDHANDLES,
			StdInput: inherited[0], StdOutput: inherited[1], StdErr: inherited[2],
		},
		ProcThreadAttributeList: attrs.List(),
	}
	const flags = windows.EXTENDED_STARTUPINFO_PRESENT | windows.CREATE_UNICODE_ENVIRONMENT | windows.CREATE_NO_WINDOW
	if err := windows.CreateProcess(executable, line, nil, nil, true, flags, &env[0], dir, &startup.StartupInfo, &info); err != nil {
		return gitProcess{}, err
	}
	windows.CloseHandle(info.Thread)
	return gitProcess{info.Process, job}, nil
}

func (p gitProcess) kill() { windows.TerminateJobObject(p.job, 1) }

func (p gitProcess) wait(ctx context.Context, _ bool, kill func()) (int, error) {
	defer windows.CloseHandle(p.process)
	defer windows.CloseHandle(p.job)
	exited := make(chan error, 1)
	go func() {
		_, err := windows.WaitForSingleObject(p.process, windows.INFINITE)
		exited <- err
	}()
	var err error
	select {
	case err = <-exited:
	case <-ctx.Done():
		kill()
		err = <-exited
	}
	if err != nil {
		return 0, err
	}
	var status uint32
	err = windows.GetExitCodeProcess(p.process, &status)
	return int(status), err
}
